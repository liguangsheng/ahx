mod mode_support;

use mode_support::{MockServer, Scenario, command, invoke};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    process::Stdio,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

fn layout() -> (tempfile::TempDir, tempfile::TempDir) {
    let home = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    fs::write(workspace.path().join("README.md"), "sandbox fixture").unwrap();
    (home, workspace)
}

fn output_json(output: &[u8]) -> Vec<Value> {
    assert!(output.ends_with(b"\n"), "JSONL must end with LF");
    output
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
        .map(|line| serde_json::from_slice(line).unwrap())
        .collect()
}

fn last_user(request: &Value) -> &str {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "user")
        .unwrap()["content"]
        .as_str()
        .unwrap()
}

#[test]
fn tools_and_skills_are_sent_in_the_actual_model_request() {
    for (flags, project_visible, skills_visible) in [
        (vec!["--approve"], true, true),
        (vec!["--no-approve"], false, true),
        (vec!["--no-skills"], false, false),
    ] {
        let server = MockServer::start(Scenario::Success);
        let (home, workspace) = layout();
        for (base, relative, name) in [
            (home.path(), "skills/global/SKILL.md", "global-skill"),
            (
                home.path(),
                ".agents/skills/shared/SKILL.md",
                "shared-skill",
            ),
            (
                workspace.path(),
                ".agents/skills/local/SKILL.md",
                "local-skill",
            ),
        ] {
            let path = base.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(
                path,
                format!("---\nname: {name}\ndescription: Use {name}\n---\nPRIVATE SKILL BODY\n"),
            )
            .unwrap();
        }
        let mut args = vec!["--no-session", "--no-context-files"];
        args.extend(flags);
        args.push("inspect");
        let output = invoke(&server, home.path(), workspace.path(), &args, None);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let requests = server.requests();
        let text = requests[0]["messages"][0]["content"].as_str().unwrap();
        for tool in ["read", "bash", "edit", "write"] {
            assert!(text.contains(&format!("- {tool}:")));
        }
        assert!(text.contains("<tools>"));
        assert!(text.contains("<model>"));
        assert_eq!(text.contains("<skills>"), skills_visible);
        assert_eq!(text.contains("<name>local-skill</name>"), project_visible);
        assert_eq!(text.contains("<name>global-skill</name>"), skills_visible);
        assert_eq!(text.contains("<name>shared-skill</name>"), skills_visible);
        assert!(!text.contains("PRIVATE SKILL BODY"));
        if skills_visible {
            assert!(text.find("<tools>").unwrap() < text.find("<skills>").unwrap());
            assert!(text.find("<skills>").unwrap() < text.find("<model>").unwrap());
        }
    }
}

#[test]
fn explicit_skill_loads_when_discovery_is_disabled() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let skill = workspace.path().join("manual/SKILL.md");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    fs::write(
        &skill,
        "---\nname: explicit-skill\ndescription: Explicitly selected\n---\nBODY\n",
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &[
            "--no-session",
            "--no-context-files",
            "--no-skills",
            "--skill",
            skill.to_str().unwrap(),
            "inspect",
        ],
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.requests();
    let text = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(text.contains("<name>explicit-skill</name>"));
    assert!(text.contains(&format!("<location>{}</location>", skill.display())));
}

#[test]
fn piped_input_is_prepended_and_messages_share_history() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["first", "second"],
        Some(b"piped prefix"),
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"ok\n");
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(last_user(&requests[0]), "piped prefix\n\nfirst");
    assert_eq!(last_user(&requests[2]), "second");
    let history = requests[2]["messages"].as_array().unwrap();
    assert!(history.iter().any(|message| {
        message["role"] == "user" && message["content"] == "piped prefix\n\nfirst"
    }));
    assert!(history.iter().any(|message| message["role"] == "tool"));
}

#[test]
fn json_mode_emits_agent_start_and_end_for_each_prompt_run() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "first", "second"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    let events = output_json(&output.stdout);
    let agent_starts: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "agent_start")
        .collect();
    let agent_ends: Vec<_> = events
        .iter()
        .filter(|event| event["type"] == "agent_end")
        .collect();
    assert_eq!(agent_starts.len(), 2, "{events:#?}");
    assert_eq!(agent_ends.len(), 2, "{events:#?}");
    assert_eq!(agent_ends[0]["reason"], "completed");
    assert_eq!(agent_ends[1]["reason"], "completed");
}

#[test]
fn redirected_stdout_selects_print_without_print_flag() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--", "-look"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"ok\n");
    assert!(output.stderr.is_empty());
    assert_eq!(last_user(&server.requests()[0]), "-look");
}

#[test]
fn json_mode_streams_pi_shaped_events_and_authoritative_messages() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "hello"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(
        output.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = output_json(&output.stdout);
    assert_eq!(records[0]["type"], "session");
    assert_eq!(records[0]["version"], 3);
    assert_eq!(records[0]["id"].as_str().unwrap().len(), 36);
    assert!(
        records[0]["timestamp"].as_str().unwrap().ends_with('Z'),
        "{}",
        records[0]
    );
    assert_eq!(
        records[0]["cwd"],
        workspace.path().to_string_lossy().as_ref()
    );
    assert_eq!(records[1], json!({"type":"agent_start"}));
    assert_eq!(records.last().unwrap()["type"], "agent_end");
    assert_eq!(records.last().unwrap()["reason"], "completed");

    let end_messages: Vec<_> = records
        .iter()
        .filter(|record| record["type"] == "message_end")
        .map(|record| record["message"].clone())
        .collect();
    assert_eq!(end_messages.len(), 4);
    assert_eq!(end_messages[0], json!({"role":"user","content":"hello"}));
    assert_eq!(end_messages[1]["role"], "assistant");
    assert_eq!(end_messages[1]["content"][0]["type"], "toolCall");
    assert_eq!(end_messages[1]["content"][0]["name"], "read");
    assert_eq!(end_messages[2]["role"], "toolResult");
    assert_eq!(
        end_messages[2]["toolCallId"],
        end_messages[1]["content"][0]["id"]
    );
    assert_eq!(end_messages[2]["content"][0]["text"], "sandbox fixture");
    assert_eq!(
        end_messages[3]["content"],
        json!([{"type":"text","text":"ok"}])
    );

    let kinds: Vec<_> = records
        .iter()
        .map(|record| record["type"].as_str().unwrap())
        .collect();
    let assistant_start = records
        .iter()
        .position(|record| {
            record["type"] == "message_start" && record["message"]["role"] == "assistant"
        })
        .unwrap();
    let update = kinds
        .iter()
        .position(|kind| *kind == "message_update")
        .unwrap();
    let tool_start = kinds
        .iter()
        .position(|kind| *kind == "tool_execution_start")
        .unwrap();
    let tool_end = kinds
        .iter()
        .position(|kind| *kind == "tool_execution_end")
        .unwrap();
    let agent_end = kinds.iter().position(|kind| *kind == "agent_end").unwrap();
    assert!(
        assistant_start < tool_start
            && tool_start < tool_end
            && tool_end < update
            && update < agent_end
    );
    assert_eq!(
        records[update]["assistantMessageEvent"]["type"],
        "text_delta"
    );
    assert!(records[tool_end]["durationMs"].as_u64().is_some());
}

#[test]
fn print_length_error_and_tool_round_limit_have_distinct_exit_contracts() {
    let (home, workspace) = layout();
    let length_server = MockServer::start(Scenario::Length);
    let length = invoke(
        &length_server,
        home.path(),
        workspace.path(),
        &["--print", "long answer"],
        None,
    );
    assert_eq!(length.status.code(), Some(1));
    assert_eq!(length.stdout, b"partial\n");
    assert!(String::from_utf8_lossy(&length.stderr).contains("长度上限"));

    let error_server = MockServer::start(Scenario::StreamError);
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"enabled\": false\n    }\n}",
    )
    .unwrap();
    let error = invoke(
        &error_server,
        home.path(),
        workspace.path(),
        &["--print", "fail"],
        None,
    );
    assert_eq!(error.status.code(), Some(1));
    assert!(error.stdout.is_empty());
    assert!(String::from_utf8_lossy(&error.stderr).contains("stream interrupted"));

    let limit_server = MockServer::start(Scenario::ToolOnly);
    let limit = invoke(
        &limit_server,
        home.path(),
        workspace.path(),
        &["--print", "limited", "--max-tool-rounds", "0"],
        None,
    );
    assert_eq!(limit.status.code(), Some(1));
    assert_eq!(limit.stdout, b"");
    assert!(String::from_utf8_lossy(&limit.stderr).contains("工具轮数上限"));
}

#[test]
fn json_length_and_tool_limit_are_events_not_invocation_failures() {
    let (home, workspace) = layout();
    let length_server = MockServer::start(Scenario::Length);
    let length = invoke(
        &length_server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "length"],
        None,
    );
    assert_eq!(length.status.code(), Some(0));
    assert!(length.stderr.is_empty());
    let records = output_json(&length.stdout);
    assert_eq!(records.last().unwrap()["reason"], "length");
    let assistant = records
        .iter()
        .find(|record| record["type"] == "message_end" && record["message"]["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["message"]["stopReason"], "length");
    assert_eq!(assistant["message"]["content"][0]["text"], "partial");

    let limit_server = MockServer::start(Scenario::ToolRoundLimit);
    let limit = invoke(
        &limit_server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "--max-tool-rounds", "0", "limited"],
        None,
    );
    assert_eq!(limit.status.code(), Some(0));
    assert!(limit.stderr.is_empty());
    let records = output_json(&limit.stdout);
    assert_eq!(records.last().unwrap()["reason"], "toolRoundLimit");
    assert!(
        records
            .iter()
            .any(|record| record["type"] == "tool_execution_end" && record["isError"] == true)
    );
}

#[test]
fn invalid_thinking_level_is_rejected_by_cli() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--thinking", "urgent", "hello"],
        None,
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(server.requests().is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("urgent"));
}

#[test]
fn no_message_without_piped_input_fails_before_startup() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(&server, home.path(), workspace.path(), &[], None);
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("需要消息参数或 stdin 输入"));
    assert!(server.requests().is_empty());
}

#[test]
fn json_model_error_is_an_event_and_keeps_zero_exit_status() {
    let server = MockServer::start(Scenario::ApiError);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "fail"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let records = output_json(&output.stdout);
    let assistant = records
        .iter()
        .find(|record| record["type"] == "message_end" && record["message"]["role"] == "assistant")
        .unwrap();
    assert_eq!(assistant["message"]["stopReason"], "error");
    assert!(
        assistant["message"]["errorMessage"]
            .as_str()
            .unwrap()
            .contains("temporarily unavailable")
    );
    assert_eq!(records.last().unwrap()["reason"], "error");
}

#[test]
fn noninteractive_trust_uses_flags_saved_choice_and_default_policy() {
    let cases = [
        ("ask", None, None, false),
        ("always", None, None, true),
        ("never", Some("--approve"), None, true),
        ("always", Some("--no-approve"), None, false),
        ("ask", None, Some(true), true),
        ("ask", None, Some(false), false),
    ];
    for (policy, flag, saved, expected_trusted) in cases {
        let server = MockServer::start(Scenario::Success);
        let (home, workspace) = layout();
        let project = workspace.path().join(".ahx");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("SYSTEM.md"), "PROJECT-TRUST-MARKER").unwrap();
        fs::write(
            home.path().join("settings.json"),
            json!({"defaultProjectTrust": policy}).to_string(),
        )
        .unwrap();
        if let Some(saved) = saved {
            let key = workspace
                .path()
                .canonicalize()
                .unwrap()
                .to_string_lossy()
                .into_owned();
            let mut trust = serde_json::Map::new();
            trust.insert(key, json!(saved));
            fs::write(
                home.path().join("trust.json"),
                serde_json::to_vec(&trust).unwrap(),
            )
            .unwrap();
        }
        let mut args = vec!["--print"];
        if let Some(flag) = flag {
            args.push(flag);
        }
        args.push("trust check");
        let output = invoke(&server, home.path(), workspace.path(), &args, None);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"ok\n");
        let system = &server.requests()[0]["messages"][0]["content"];
        assert_eq!(
            system.as_str().unwrap().contains("PROJECT-TRUST-MARKER"),
            expected_trusted
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stderr).contains("已跳过 .ahx/SYSTEM.md"),
            !expected_trusted
        );
    }
}

#[cfg(unix)]
#[test]
fn sigint_cancels_print_turn_and_exits_nonzero() {
    let server = MockServer::start(Scenario::Hold);
    let (home, workspace) = layout();
    let child = command(&server, home.path(), workspace.path())
        .args(["--print", "wait for signal"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.requests().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!server.requests().is_empty(), "model request did not start");
    let pid = child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-INT", &pid])
            .status()
            .unwrap()
            .success()
    );
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("已中断"));
}

/// 打印和 JSON 模式没有人能回答，启用了提问也不提供给模型。
#[test]
fn questions_are_not_offered_without_an_interface() {
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        r#"{"defaultTools":["+ask_user_question"]}"#,
    )
    .unwrap();
    for mode in [&["--print"][..], &["--mode", "json"]] {
        let server = MockServer::start(Scenario::Success);
        let arguments = [mode, &["--no-session", "hello"]].concat();
        let output = invoke(&server, home.path(), workspace.path(), &arguments, None);
        assert_eq!(output.status.code(), Some(0));
        let request = server.requests()[0].to_string();
        assert!(request.contains("\"bash\"") && !request.contains("ask_user_question"));
    }
}

#[test]
fn todo_is_opt_in_and_its_plan_is_saved_with_the_tool_result() {
    let tool_names = |request: &Value| -> Vec<String> {
        let tools = request["tools"].as_array().unwrap();
        tools
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap().to_owned())
            .collect()
    };
    let (home, workspace) = layout();
    let defaults = ["read", "bash", "edit", "write"];

    let server = MockServer::start(Scenario::TodoPlan);
    invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--no-session", "plan"],
        None,
    );
    assert_eq!(tool_names(&server.requests()[0]), defaults);

    fs::write(
        home.path().join("settings.json"),
        r#"{"defaultTools":["+todo"]}"#,
    )
    .unwrap();
    let server = MockServer::start(Scenario::TodoPlan);
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "plan"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));

    let requests = server.requests();
    assert_eq!(tool_names(&requests[0])[..4], defaults);
    assert_eq!(tool_names(&requests[0])[4..], ["todo"]);
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    assert!(system.contains("- todo: Track multi-step work in a phased task plan"));
    assert_eq!(
        requests[1]["messages"].as_array().unwrap().last().unwrap()["content"],
        "Todo: 1 pending\nBuild:\n  ○ Write state"
    );

    let entries = read_session(&session_files(home.path())[0]);
    let result = entries
        .iter()
        .find(|entry| entry["message"]["role"] == "toolResult")
        .unwrap();
    assert_eq!(
        result["message"]["details"]["state"],
        json!({"phases":[{"name":"Build", "tasks":[
            {"name":"Write state", "description":"The plan rules.", "status":"pending"}
        ]}]})
    );
}

/// 打印和 JSON 模式没有后台：派出去就等结果，也没有“停下”这个工具。
#[test]
fn subagents_are_waited_for_without_an_interface() {
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        r#"{"defaultTools":["+agent"]}"#,
    )
    .unwrap();
    for mode in ["text", "json"] {
        let server = MockServer::start(Scenario::Delegate);
        let args = ["--print", "--mode", mode, "map"];
        let output = invoke(&server, home.path(), workspace.path(), &args, None);
        assert_eq!(output.status.code(), Some(0));

        let requests = server.requests();
        assert_eq!(requests.len(), 3);
        let tools = requests[0]["tools"].as_array().unwrap();
        let names = tools.iter().map(|tool| &tool["function"]["name"]);
        assert_eq!(names.skip(4).collect::<Vec<_>>(), ["agent", "agent_send"]);
        let parameters = &tools[4]["function"]["parameters"]["properties"];
        assert!(parameters["run_in_background"].is_null());
        assert_eq!(requests[1]["messages"][1]["content"], "Map the crate.");
        let result = requests[2]["messages"].as_array().unwrap().last().unwrap();
        let report = result["content"].as_str().unwrap();
        assert!(report.ends_with("\n\nOne entry point."), "{report}");

        let stdout = String::from_utf8(output.stdout).unwrap();
        match mode {
            "text" => assert_eq!(stdout, "ok\n"),
            _ => {
                let events = stdout
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap());
                let events: Vec<Value> = events.collect();
                let ends = |event: &&Value| event["type"] == "tool_execution_end";
                let end = events.iter().find(ends).unwrap();
                assert_eq!(end["toolName"], "agent");
                assert_eq!(end["result"]["details"]["state"], "finished");
            }
        }
    }
}

/// 只回同一个网页的代理；返回地址，和收到的请求行。
fn proxy(page: String) -> (String, mpsc::Receiver<String>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (sender, requests) = mpsc::channel();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let head: Vec<_> = lines
                .by_ref()
                .map_while(Result::ok)
                .take_while(|line| !line.is_empty())
                .collect();
            let _ = sender.send(head[0].clone());
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}",
                page.len()
            );
        }
    });
    (url, requests)
}

/// 网站都经过 `proxy`，模型的服务直接连。
fn online(
    server: &MockServer,
    home: &std::path::Path,
    workspace: &std::path::Path,
    proxy: &str,
) -> std::process::Command {
    let mut command = command(server, home, workspace);
    command
        .env("http_proxy", proxy)
        .env("https_proxy", proxy)
        .env("no_proxy", "127.0.0.1")
        .stdin(Stdio::null());
    command
}

fn long_page() -> String {
    format!("<h1>Guide</h1>{}", "<p>One more line.</p>".repeat(1_000))
}

/// 长网页由另一次请求读，会话只收到它的回答；那次请求花的写在工具的事件和会话里。
#[test]
fn a_long_page_is_read_in_a_request_of_its_own() {
    let (home, workspace) = layout();
    let (proxy, fetched) = proxy(long_page());
    let server = MockServer::start(Scenario::Online);
    let output = online(&server, home.path(), workspace.path(), &proxy)
        .args(["--mode", "json", "--tools", "web_fetch", "look"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));
    // 代理照环境变量。
    let line = fetched.recv().unwrap();
    assert_eq!(line, "GET http://docs.example:8080/guide HTTP/1.1");

    let requests = server.requests();
    let [_, reading, last] = requests.as_slice() else {
        panic!("{requests:#?}");
    };
    let [system, question] = reading["messages"].as_array().unwrap().as_slice() else {
        panic!("{reading:#?}");
    };
    assert!(
        system["content"]
            .as_str()
            .unwrap()
            .starts_with("You read a web page")
    );
    let question = question["content"].as_str().unwrap();
    assert!(question.contains("\n# Guide\n\nOne more line.\n"));
    assert!(question.ends_with("\n\nRequest: what is new"));
    let result = last["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(result["content"], "It adds sites.");

    let events = output_json(&output.stdout);
    let ends = |event: &&Value| event["type"] == "tool_execution_end";
    let end = events.iter().find(ends).unwrap();
    assert_eq!(end["usage"]["totalTokens"], 4);
    let entries = read_session(&session_files(home.path())[0]);
    let result = |entry: &&Value| entry["message"]["role"] == "toolResult";
    let result = entries.iter().find(result).unwrap();
    let asked = &result["message"]["asked"];
    assert_eq!(asked[0]["model"], "test-model");
    assert_eq!(asked[0]["usage"]["totalTokens"], 4);
}

/// 子代理读长网页也用它自己的模型，花的记在它的会话里。
#[test]
fn a_subagent_reads_a_long_page_with_its_own_model() {
    let (home, workspace) = layout();
    let server = MockServer::start(Scenario::Online);
    let settings = json!({
        "defaultTools":["+agent", "+web_fetch"],
        "providers":{"p":{
            "api":"openai-completions", "baseUrl":server.url, "apiKey":"x",
            "models":{"other":{"model":"other-id"}}
        }}
    });
    fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    let (proxy, _fetched) = proxy(long_page());
    let output = online(&server, home.path(), workspace.path(), &proxy)
        .args(["--print", "look"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0));

    let requests = server.requests();
    let models: Vec<_> = requests.iter().map(|request| &request["model"]).collect();
    let (own, others) = ("test-model", "other-id");
    assert_eq!(models, [own, others, others, others, own]);
    assert!(requests[2]["tools"].is_null(), "第三次是在读网页");

    let files = session_files(home.path());
    let [theirs, main] = files.as_slice() else {
        panic!("{files:#?}");
    };
    assert!(!fs::read_to_string(main).unwrap().contains("\"asked\""));
    let entries = read_session(theirs);
    let result = |entry: &&Value| entry["message"]["role"] == "toolResult";
    let result = entries.iter().find(result).unwrap();
    assert_eq!(result["message"]["asked"][0]["model"], others);
}

/// 联网的工具用不了，或者没有照设置来，启动时就说；没打开的不说。
#[test]
fn what_keeps_a_web_tool_from_working_is_said_at_the_start() {
    let (home, workspace) = layout();
    fs::write(home.path().join("settings.json"), r#"{"webModel":"nope"}"#).unwrap();
    let server = MockServer::start(Scenario::Thinking);
    for (tool, expected) in [
        ("web_search", "web_search：没有环境变量 EXA_API_KEY"),
        ("web_fetch", "webModel：没有叫 nope 的模型"),
        ("read", ""),
    ] {
        let args = ["--print", "--tools", tool, "hi"];
        let output = invoke(&server, home.path(), workspace.path(), &args, None);
        let warnings = String::from_utf8(output.stderr).unwrap();
        assert!(warnings.contains(expected), "{warnings}");
        assert_eq!(
            warnings.lines().count(),
            usize::from(tool != "read"),
            "{warnings}"
        );
    }
}

/// 密钥在环境变量里。没有时告诉模型，由它转告；有就去问，这里到代理为止。
#[test]
fn searching_takes_its_key_from_the_environment() {
    let (home, workspace) = layout();
    let server = MockServer::start(Scenario::Online);
    let args = ["--print", "--tools", "web_search", "look"];
    let output = invoke(&server, home.path(), workspace.path(), &args, None);
    assert_eq!(output.status.code(), Some(0));
    let requests = server.requests();
    let result = requests[1]["messages"].as_array().unwrap().last().unwrap();
    let result = result["content"].as_str().unwrap();
    assert!(
        result.starts_with("Search failed: EXA_API_KEY is not set."),
        "{result}"
    );

    let (proxy, asked) = proxy(String::new());
    let mut searching = online(&server, home.path(), workspace.path(), &proxy)
        .env("EXA_API_KEY", "x")
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let line = asked.recv_timeout(Duration::from_secs(10));
    searching.kill().unwrap();
    let output = searching.wait_with_output().unwrap();
    assert_eq!(line.unwrap(), "CONNECT api.exa.ai:443 HTTP/1.1");
    assert_eq!(String::from_utf8(output.stderr).unwrap(), "");
}

fn send_signal(signal: &str, pid: &str) -> bool {
    std::process::Command::new("kill")
        .args([signal, pid])
        .stderr(Stdio::null())
        .status()
        .unwrap()
        .success()
}

fn wait_until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn exit_signals_end_the_running_command_and_set_the_exit_code() {
    for (signal, mode, code) in [
        ("-TERM", "--print", 143),
        ("-HUP", "--print", 129),
        ("-TERM", "--mode=json", 143),
        ("-INT", "--mode=json", 130),
    ] {
        let server = MockServer::start(Scenario::LongCommand);
        let (home, workspace) = layout();
        let child = command(&server, home.path(), workspace.path())
            .args([mode, "start a long command"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let pid_file = workspace.path().join("command.pid");
        wait_until("command started", || {
            fs::read_to_string(&pid_file).is_ok_and(|pid| pid.ends_with('\n'))
        });
        let command_pid = fs::read_to_string(&pid_file).unwrap().trim().to_owned();
        assert!(send_signal("-0", &command_pid), "command is running");

        assert!(send_signal(signal, &child.id().to_string()));
        let output = child.wait_with_output().unwrap();

        assert_eq!(output.status.code(), Some(code), "{signal} {mode}");
        wait_until("command ended", || !send_signal("-0", &command_pid));
    }
}

#[test]
fn hangup_is_ignored_when_started_with_nohup() {
    let server = MockServer::start(Scenario::Hold);
    let (home, workspace) = layout();
    let ahx = command(&server, home.path(), workspace.path());
    let mut nohup = std::process::Command::new("sh");
    nohup
        .args(["-c", "trap '' HUP; exec \"$0\" \"$@\""])
        .arg(ahx.get_program())
        .args(ahx.get_args())
        .args(["--print", "keep running"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, value) in ahx.get_envs() {
        match value {
            Some(value) => nohup.env(name, value),
            None => nohup.env_remove(name),
        };
    }
    let mut child = nohup.spawn().unwrap();
    wait_until("model request started", || !server.requests().is_empty());

    let pid = child.id().to_string();
    assert!(send_signal("-HUP", &pid));
    thread::sleep(Duration::from_millis(300));
    assert!(child.try_wait().unwrap().is_none(), "still running");

    assert!(send_signal("-TERM", &pid));
    assert_eq!(child.wait().unwrap().code(), Some(143));
}

#[test]
fn retry_events_skip_failed_replies_and_reset_after_success() {
    let server = MockServer::start(Scenario::Flaky503);
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 10,\n        \"maxRetries\": 3\n    }\n}",
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "retry me"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    assert_eq!(server.requests().len(), 3);
    let records = output_json(&output.stdout);
    assert_eq!(
        records
            .iter()
            .filter(|record| record["type"] == "auto_retry_start")
            .count(),
        2
    );
    assert!(records.iter().any(|record| {
        record["type"] == "auto_retry_end" && record["success"] == true && record["attempt"] == 2
    }));
    for request in &server.requests()[1..] {
        assert!(
            !request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|message| {
                    message["role"] == "assistant" && message["stopReason"] == "error"
                })
        );
    }

    let print_server = MockServer::start(Scenario::Flaky503);
    let print_output = invoke(
        &print_server,
        home.path(),
        workspace.path(),
        &["--print", "retry stderr"],
        None,
    );
    assert_eq!(print_output.status.code(), Some(0));
    assert_eq!(print_output.stdout, b"ok\n");
    assert!(String::from_utf8_lossy(&print_output.stderr).contains("重试"));
}

#[test]
fn stream_failure_is_retried_and_then_emits_final_error() {
    let server = MockServer::start(Scenario::StreamError);
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 2,\n        \"maxRetries\": 2\n    }\n}",
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "stream"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests().len(), 3);
    let records = output_json(&output.stdout);
    assert_eq!(records.last().unwrap()["reason"], "error");
    assert_eq!(
        records
            .iter()
            .filter(|record| record["type"] == "auto_retry_start")
            .count(),
        2
    );
}
#[test]
fn retry_exhaustion_emits_final_error_after_configured_attempts() {
    let server = MockServer::start(Scenario::Always503);
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 2,\n        \"maxRetries\": 3\n    }\n}",
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "never recovers"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests().len(), 4);
    let records = output_json(&output.stdout);
    assert_eq!(records.last().unwrap()["reason"], "error");
    assert_eq!(
        records
            .iter()
            .filter(|record| record["type"] == "auto_retry_start")
            .count(),
        3
    );
    assert!(records.iter().any(|record| {
        record["type"] == "auto_retry_end"
            && record["success"] == false
            && record["finalError"].as_str().is_some()
    }));
}
#[test]
fn retry_policy_covers_disabled_auth_bad_request_and_quota() {
    for scenario in [
        Scenario::Unauthorized,
        Scenario::BadRequest,
        Scenario::Quota429,
    ] {
        let server = MockServer::start(scenario);
        let (home, workspace) = layout();
        fs::write(
            home.path().join("settings.json"),
            "{\n    \"retry\": {\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 2,\n        \"maxRetries\": 3\n    }\n}",
        )
        .unwrap();
        let output = invoke(
            &server,
            home.path(),
            workspace.path(),
            &["--mode", "json", "fail"],
            None,
        );
        assert_eq!(output.status.code(), Some(0));
        assert_eq!(server.requests().len(), 1);
        assert!(
            !output_json(&output.stdout)
                .iter()
                .any(|record| record["type"] == "auto_retry_start")
        );
    }

    let server = MockServer::start(Scenario::Flaky503);
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"enabled\": false,\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 2\n    }\n}",
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "disabled"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests().len(), 1);
    assert!(
        !output_json(&output.stdout)
            .iter()
            .any(|record| record["type"] == "auto_retry_start")
    );
}

#[test]
fn ordinary_429_is_retryable_but_quota_429_is_not() {
    let server = MockServer::start(Scenario::Rate429);
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 2,\n        \"maxRetries\": 1\n    }\n}",
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "rate"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests().len(), 2);
    assert!(
        output_json(&output.stdout)
            .iter()
            .any(|record| record["type"] == "auto_retry_start")
    );
}

#[test]
fn thinking_level_maps_streaming_json_and_print_output() {
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        r#"{
    "defaultThinkingLevel": "high",
    "models": {
        "test-model": {
            "reasoning": true,
            "thinkingLevelMap": {
                "off": "none",
                "minimal": false,
                "high": "deep",
                "xhigh": "xhigh-provider"
            },
            "compat": {
                "supportsReasoningEffort": true
            }
        }
    }
}"#,
    )
    .unwrap();

    let server = MockServer::start(Scenario::Thinking);
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "--thinking", "high", "explain"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests()[0]["reasoning_effort"], "deep");
    let records = output_json(&output.stdout);
    assert!(records.iter().any(|record| {
        record["type"] == "message_update"
            && record["assistantMessageEvent"]["type"] == "thinking_delta"
            && record["assistantMessageEvent"]["delta"] == "private thought"
    }));
    let assistant = records
        .iter()
        .find(|record| record["type"] == "message_end" && record["message"]["role"] == "assistant")
        .unwrap();
    assert_eq!(
        assistant["message"]["content"],
        json!([
            {"type":"thinking","thinking":"private thought"},
            {"type":"text","text":"answer"}
        ])
    );

    let off_server = MockServer::start(Scenario::Thinking);
    let off = invoke(
        &off_server,
        home.path(),
        workspace.path(),
        &["--print", "--thinking", "off", "disable"],
        None,
    );
    assert_eq!(off.status.code(), Some(0));
    assert_eq!(off_server.requests()[0]["reasoning_effort"], "none");
    assert_eq!(off.stdout, b"answer\n");

    let print_server = MockServer::start(Scenario::Thinking);
    let printed = invoke(
        &print_server,
        home.path(),
        workspace.path(),
        &["--print", "--thinking", "high", "print"],
        None,
    );
    assert_eq!(printed.status.code(), Some(0));
    assert_eq!(printed.stdout, b"answer\n");
    assert!(!String::from_utf8_lossy(&printed.stdout).contains("private thought"));
}

#[test]
fn hidden_and_unsupported_thinking_levels_clamp_with_a_notice() {
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        r#"{
    "models": {
        "test-model": {
            "reasoning": true,
            "thinkingLevelMap": {
                "off": "none",
                "minimal": false,
                "xhigh": "extended"
            }
        }
    }
}"#,
    )
    .unwrap();
    let server = MockServer::start(Scenario::Thinking);
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--thinking", "minimal", "clamp"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(server.requests()[0]["reasoning_effort"], "none");
    assert!(String::from_utf8_lossy(&output.stderr).contains("已切换到 off"));

    let no_reasoning = MockServer::start(Scenario::Thinking);
    fs::write(home.path().join("settings.json"), "{}").unwrap();
    let output = invoke(
        &no_reasoning,
        home.path(),
        workspace.path(),
        &["--print", "--thinking", "high", "unsupported"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(no_reasoning.requests()[0].get("reasoning_effort").is_none());
    assert!(String::from_utf8_lossy(&output.stderr).contains("已切换到 off"));
}

#[test]
fn zai_thinking_replay_obeys_compatibility_settings() {
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        r#"{
    "models": {
        "test-model": {
            "reasoning": true,
            "compat": {
                "thinkingFormat": "zai",
                "supportsReasoningEffort": true,
                "requiresReasoningContentOnAssistantMessages": true
            }
        }
    }
}"#,
    )
    .unwrap();
    let server = MockServer::start(Scenario::Thinking);
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--thinking", "high", "first", "second"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(output.stdout, b"answer\n");
    let requests = server.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0]["thinking"],
        json!({"type":"enabled","clear_thinking":false})
    );
    assert_eq!(requests[0]["reasoning_effort"], "high");
    let replayed = requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .unwrap();
    assert_eq!(replayed["reasoning_content"], "");
    assert_eq!(replayed["content"], "answer");
    assert!(!replayed.to_string().contains("private thought"));
}

#[test]
fn retry_after_delay_is_honored_and_capped_by_policy() {
    let server = MockServer::start(Scenario::RetryAfter503);
    let (home, workspace) = layout();
    fs::write(
        home.path().join("settings.json"),
        "{\n    \"retry\": {\n        \"baseDelayMs\": 1,\n        \"maxDelayMs\": 1100,\n        \"maxRetries\": 1\n    }\n}",
    )
    .unwrap();
    let started = Instant::now();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--mode", "json", "retry-after"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(started.elapsed() >= Duration::from_millis(800));
    let retry = output_json(&output.stdout)
        .into_iter()
        .find(|record| record["type"] == "auto_retry_start")
        .unwrap();
    assert!(retry["delayMs"].as_u64().unwrap() >= 1_000);
}

fn session_files(home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    let root = home.join("sessions");
    let mut stack = vec![root];
    while let Some(directory) = stack.pop() {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn read_session(path: &std::path::Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn print_and_json_modes_persist_sessions_with_the_pi_header() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "hello"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));

    let files = session_files(home.path());
    assert_eq!(files.len(), 1, "{files:?}");
    let lines = read_session(&files[0]);
    let header = &lines[0];
    assert_eq!(header["type"], "session");
    assert_eq!(header["version"], 3);
    assert_eq!(header["cwd"], workspace.path().to_string_lossy().as_ref());
    assert!(
        files[0]
            .parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("--")
    );
    let kinds: Vec<&str> = lines
        .iter()
        .skip(1)
        .map(|line| line["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds[0], "message");
    assert_eq!(lines[1]["message"]["role"], "system");
    assert!(kinds.contains(&"message"));
    assert!(
        lines
            .iter()
            .any(|line| line["message"]["role"] == "assistant")
    );
    assert!(
        lines
            .iter()
            .any(|line| line["message"]["role"] == "toolResult")
    );
    for line in lines.iter().skip(1) {
        assert_eq!(line["id"].as_str().unwrap().len(), 8, "{line}");
        assert!(line["timestamp"].as_str().unwrap().ends_with('Z'));
    }

    // JSON 模式首行与文件 header 一致。
    let (home2, workspace2) = layout();
    let output = invoke(
        &server,
        home2.path(),
        workspace2.path(),
        &["--mode", "json", "hello"],
        None,
    );
    let records = output_json(&output.stdout);
    let files = session_files(home2.path());
    assert_eq!(files.len(), 1);
    let lines = read_session(&files[0]);
    assert_eq!(records[0], lines[0]);
}

#[test]
fn no_session_writes_nothing_and_session_dir_overrides_location() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--no-session", "hello"],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(session_files(home.path()).is_empty());

    let custom = home.path().join("custom-sessions");
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &[
            "--print",
            "--session-dir",
            custom.to_str().unwrap(),
            "hello",
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(0));
    assert!(session_files(home.path()).is_empty());
    let files: Vec<_> = fs::read_dir(&custom)
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
}

#[cfg(unix)]
#[test]
fn kill_9_keeps_every_written_line_parseable() {
    let server = MockServer::start(Scenario::Hold);
    let (home, workspace) = layout();
    let mut child = command(&server, home.path(), workspace.path())
        .args(["--print", "kill me"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while server.requests().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    // 请求已经发出，说明 system 与 user 条目都已刷盘。
    let files = session_files(home.path());
    assert_eq!(files.len(), 1, "{files:?}");
    let before = read_session(&files[0]);
    assert!(before.len() >= 3, "{before:#?}");
    child.kill().unwrap();
    let _ = child.wait();

    let lines = read_session(&files[0]);
    assert!(lines.len() >= before.len(), "{lines:#?}");
    assert_eq!(lines[0]["type"], "session");
    assert_eq!(lines[1]["message"]["role"], "system");
    assert!(
        lines
            .iter()
            .any(|entry| entry["type"] == "message" && entry["message"]["role"] == "user")
    );
}

#[test]
fn image_file_argument_is_sent_as_a_model_attachment() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    fs::write(
        workspace.path().join("tiny.png"),
        [
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0,
        ],
    )
    .unwrap();
    fs::write(
        home.path().join("settings.json"),
        json!({"models":{"test-model":{"input":["text","image"]}}}).to_string(),
    )
    .unwrap();
    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &[
            "--no-session",
            "--no-context-files",
            "--print",
            "@tiny.png",
            "describe image",
        ],
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request = &server.requests()[0];
    let user = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    assert!(user["content"].is_array(), "{user}");
    let blocks = user["content"].as_array().unwrap();
    assert!(blocks.iter().any(
        |block| block["type"] == "text" && block["text"].as_str().unwrap().contains("tiny.png")
    ));
    assert!(
        blocks.iter().any(|block| {
            block["type"] == "image_url"
                && block["image_url"]["url"] == "data:image/png;base64,iVBORw0KGgoAAAAA"
        }),
        "{blocks:?}"
    );

    let json_server = MockServer::start(Scenario::Success);
    let output = invoke(
        &json_server,
        home.path(),
        workspace.path(),
        &[
            "--no-session",
            "--no-context-files",
            "--mode",
            "json",
            "@tiny.png",
            "describe image",
        ],
        None,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let records = output_json(&output.stdout);
    let user = records
        .iter()
        .find(|record| record["type"] == "message_end" && record["message"]["role"] == "user")
        .unwrap();
    assert_eq!(user["message"]["content"][1]["type"], "image");
    assert_eq!(user["message"]["content"][1]["data"], "iVBORw0KGgoAAAAA");
}

#[test]
fn image_file_argument_is_rejected_when_model_is_text_only() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    fs::write(
        workspace.path().join("tiny.png"),
        [
            0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n', 0, 0, 0, 0,
        ],
    )
    .unwrap();
    fs::write(
        home.path().join("settings.json"),
        json!({"models":{"test-model":{"input":["text"]}}}).to_string(),
    )
    .unwrap();

    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--no-session", "--no-context-files", "--print", "@tiny.png"],
        None,
    );

    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not configured to accept images"));
    assert!(
        server.requests().is_empty(),
        "text-only model must not receive the image"
    );
}

#[test]
fn continue_resumes_history_and_preserves_the_previous_request_prefix() {
    let first_server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let first = invoke(
        &first_server,
        home.path(),
        workspace.path(),
        &["--print", "hello"],
        None,
    );
    assert_eq!(first.status.code(), Some(0));
    let previous = first_server.requests();
    assert_eq!(previous.len(), 2);

    let second_server = MockServer::start(Scenario::Success);
    let second = invoke(
        &second_server,
        home.path(),
        workspace.path(),
        &["--print", "-c", "next"],
        None,
    );
    assert_eq!(
        second.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let requests = second_server.requests();
    assert_eq!(requests.len(), 2);
    let previous_messages = previous.last().unwrap()["messages"].as_array().unwrap();
    let resumed_messages = requests[0]["messages"].as_array().unwrap();
    assert!(resumed_messages.len() > previous_messages.len());
    let previous_prefix: Vec<Vec<u8>> = previous_messages[..]
        .iter()
        .map(|message| serde_json::to_vec(message).unwrap())
        .collect();
    let resumed_prefix: Vec<Vec<u8>> = resumed_messages[..previous_messages.len()]
        .iter()
        .map(|message| serde_json::to_vec(message).unwrap())
        .collect();
    assert_eq!(
        resumed_prefix, previous_prefix,
        "request message bytes diverged"
    );
    assert_eq!(
        resumed_messages[previous_messages.len()]["role"],
        "assistant"
    );
    assert_eq!(
        resumed_messages[previous_messages.len() + 1]["content"],
        "next"
    );
    assert_eq!(requests[0]["tools"], previous[1]["tools"]);
}

#[test]
fn session_path_resumes_and_fork_copies_to_a_new_working_directory() {
    let first_server = MockServer::start(Scenario::Success);
    let (home, source_workspace) = layout();
    let first = invoke(
        &first_server,
        home.path(),
        source_workspace.path(),
        &["--print", "source message"],
        None,
    );
    assert_eq!(first.status.code(), Some(0));
    let source_file = session_files(home.path()).pop().unwrap();
    let source_before = fs::read_to_string(&source_file).unwrap();

    let resume_server = MockServer::start(Scenario::Success);
    let resumed = invoke(
        &resume_server,
        home.path(),
        source_workspace.path(),
        &[
            "--print",
            "--session",
            source_file.to_str().unwrap(),
            "resumed",
        ],
        None,
    );
    assert_eq!(resumed.status.code(), Some(0));
    let resumed_messages = &resume_server.requests()[0]["messages"];
    assert!(
        resumed_messages
            .as_array()
            .unwrap()
            .iter()
            .any(|message| { message["role"] == "user" && message["content"] == "source message" })
    );
    let id_session = MockServer::start(Scenario::Success);
    let header = read_session(&source_file)[0].clone();
    let prefix = &header["id"].as_str().unwrap()[..8];
    let by_id = invoke(
        &id_session,
        home.path(),
        source_workspace.path(),
        &["--print", "--session", prefix, "id resumed"],
        None,
    );
    assert_eq!(by_id.status.code(), Some(0));
    assert!(
        id_session.requests()[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["role"] == "user" && message["content"] == "source message")
    );

    let alternate_workspace = tempdir().unwrap();
    fs::write(
        alternate_workspace.path().join("README.md"),
        "alternate fixture",
    )
    .unwrap();
    let explicit_server = MockServer::start(Scenario::Success);
    let explicit_workspace = invoke(
        &explicit_server,
        home.path(),
        alternate_workspace.path(),
        &[
            "--print",
            "--session",
            source_file.to_str().unwrap(),
            "explicit workspace",
        ],
        None,
    );
    assert_eq!(explicit_workspace.status.code(), Some(0));
    let explicit_requests = explicit_server.requests();
    let tool_results = explicit_requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(tool_results.last().unwrap()["content"], "sandbox fixture");

    let source_after_resume = fs::read_to_string(&source_file).unwrap();
    assert!(source_after_resume.starts_with(&source_before));
    let resumed_entries = read_session(&source_file);
    assert!(resumed_entries.iter().any(|entry| {
        entry["type"] == "message"
            && entry["message"]["role"] == "user"
            && entry["message"]["content"] == "resumed"
    }));

    let target = tempdir().unwrap();
    let fork_server = MockServer::start(Scenario::Success);
    let forked = invoke(
        &fork_server,
        home.path(),
        target.path(),
        &["--print", "--fork", source_file.to_str().unwrap(), "forked"],
        None,
    );
    assert_eq!(forked.status.code(), Some(0));
    let target_files: Vec<_> = session_files(home.path())
        .into_iter()
        .filter(|path| {
            read_session(path)
                .first()
                .is_some_and(|header| header["cwd"] == target.path().to_string_lossy().as_ref())
        })
        .collect();
    assert_eq!(target_files.len(), 1, "{target_files:?}");
    let fork_lines = read_session(&target_files[0]);
    assert_eq!(
        fork_lines[0]["cwd"],
        target.path().to_string_lossy().as_ref()
    );
    assert_eq!(
        fork_lines[0]["parentSession"],
        source_file.to_string_lossy().as_ref()
    );
    assert_eq!(
        fs::read_to_string(&source_file).unwrap(),
        source_after_resume,
        "fork must not modify the source session"
    );

    let target_by_id = tempdir().unwrap();
    let global_id_server = MockServer::start(Scenario::Success);
    let source_id = read_session(&source_file)[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let global = invoke(
        &global_id_server,
        home.path(),
        target_by_id.path(),
        &["--print", "--session", &source_id, "global fork"],
        None,
    );
    assert_ne!(global.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&global.stderr).contains("使用 --fork"));
    assert!(session_files(home.path()).iter().all(|path| {
        read_session(path)
            .first()
            .is_none_or(|header| header["cwd"] != target_by_id.path().to_string_lossy().as_ref())
    }));

    fs::remove_dir_all(source_workspace.path()).unwrap();
    let missing_cwd_server = MockServer::start(Scenario::Success);
    let missing_cwd = invoke(
        &missing_cwd_server,
        home.path(),
        target_by_id.path(),
        &[
            "--print",
            "--session",
            source_file.to_str().unwrap(),
            "missing cwd",
        ],
        None,
    );
    assert_ne!(missing_cwd.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&missing_cwd.stderr).contains("工作目录不存在"));
}

#[test]
fn compressed_session_resumes_summary_and_retained_messages() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let original = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "source message"],
        None,
    );
    assert_eq!(original.status.code(), Some(0));
    let path = session_files(home.path()).pop().unwrap();
    let entries = read_session(&path);
    let first_user = entries
        .iter()
        .find(|entry| entry["message"]["role"] == "user")
        .unwrap();
    let leaf = entries.last().unwrap()["id"].clone();
    let compaction = json!({
        "type":"compaction",
        "id":"f00dcafe",
        "parentId":leaf,
        "timestamp":"2026-12-16T00:00:01.000Z",
        "summary":"## Goal\\nPreserve source context.",
        "firstKeptEntryId":first_user["id"],
        "tokensBefore":20000,
        "usage":{"input":100,"output":20,"cacheRead":0,"cacheWrite":0,"totalTokens":120,"cost":{"input":0.0,"output":0.0,"cacheRead":0.0,"cacheWrite":0.0,"total":0.0}},
        "systemMessage":{"role":"system","content":entries[1]["message"]["content"],"timestamp":1797442318000u64},
    });
    use std::io::Write;
    writeln!(
        fs::OpenOptions::new().append(true).open(&path).unwrap(),
        "{compaction}"
    )
    .unwrap();

    let resumed_server = MockServer::start(Scenario::Success);
    let resumed = invoke(
        &resumed_server,
        home.path(),
        workspace.path(),
        &[
            "--print",
            "--session",
            path.to_str().unwrap(),
            "continue compressed",
        ],
        None,
    );
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let resumed_requests = resumed_server.requests();
    let messages = resumed_requests[0]["messages"].as_array().unwrap();
    assert!(
        messages.iter().any(|message| {
            message["role"] == "user"
                && message["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("compacted into the following summary"))
                && message["content"]
                    .as_str()
                    .unwrap()
                    .contains("Preserve source context")
        }),
        "{messages:#?}"
    );
    assert!(
        messages
            .iter()
            .any(|message| message["role"] == "user" && message["content"] == "source message"),
        "{messages:#?}"
    );
    assert_eq!(last_user(&resumed_requests[0]), "continue compressed");
}

#[test]
fn session_flags_reject_pi_conflicts_and_name_is_persisted() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    for args in [
        vec!["--fork", "id", "--continue", "hello"],
        vec!["--fork", "id", "--resume", "hello"],
        vec!["--fork", "id", "--session", "id", "hello"],
        vec!["--fork", "id", "--no-session", "hello"],
    ] {
        let output = invoke(&server, home.path(), workspace.path(), &args, None);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    for args in [
        vec!["--continue", "--resume", "hello"],
        vec!["--continue", "--session", "missing", "hello"],
    ] {
        let output = invoke(&server, home.path(), workspace.path(), &args, None);
        assert_ne!(output.status.code(), Some(2), "{args:?}");
    }

    let output = invoke(
        &server,
        home.path(),
        workspace.path(),
        &["--print", "--name", "named session", "hello"],
        None,
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let path = session_files(home.path()).pop().unwrap();
    let entries = read_session(&path);
    assert!(
        entries
            .iter()
            .any(|entry| { entry["type"] == "session_info" && entry["name"] == "named session" })
    );
}

/// 不带端点参数启动一次，返回请求里的模型和 stderr。
fn started_model(
    server: &MockServer,
    home: &std::path::Path,
    workspace: &std::path::Path,
    args: &[&str],
) -> (Value, String) {
    let before = server.requests().len();
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_ahx"))
        .args(["--print", "hello", "--workspace"])
        .arg(workspace)
        .args(args)
        .current_dir(workspace)
        .env_clear()
        .env("HOME", home)
        .env("AHX_HOME", home)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(output.status.success(), "{args:?}: {stderr}");
    (server.requests()[before]["model"].clone(), stderr)
}

/// `coder` 是上次切换的模型，`alpha` 排在最前；内置的 gpt-4o-mini 发往顶层 baseUrl。
fn gateway_settings(server: &MockServer) -> Value {
    json!({
        "baseUrl": server.url,
        "providers": {"gateway": {
            "baseUrl": server.url,
            "models": {
                "alpha": {"model": "alpha-id"},
                "coder": {"model": "coder-id"},
                "other": {"model": "other-id"}
            }
        }}
    })
}

const LAST_MODEL: &str = r#"{"lastModel": {"provider": "gateway", "model": "coder"}}"#;

#[test]
fn the_last_switched_model_only_fills_in_for_missing_defaults() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let config = home.path().join("settings.json");
    let state = home.path().join("state.json");
    fs::write(&state, LAST_MODEL).unwrap();
    let config_path = config.to_str().unwrap();
    for (extra, args, expected) in [
        (json!({}), vec![], "coder-id"),
        (json!({"defaultModel": "other"}), vec![], "other-id"),
        (json!({"model": "other"}), vec![], "other-id"),
        (json!({"defaultProvider": "gateway"}), vec![], "alpha-id"),
        (json!({}), vec!["--model", "other"], "other-id"),
        (json!({}), vec!["--provider", "gateway"], "alpha-id"),
        // 只指定地址或密钥时也不用，否则它们会落到别的 provider 上。
        (json!({}), vec!["--base-url", &server.url], "gpt-4o-mini"),
        (json!({}), vec!["--api-key", "secret"], "gpt-4o-mini"),
        (json!({}), vec!["--config", config_path], "alpha-id"),
    ] {
        let mut settings = gateway_settings(&server);
        for (key, value) in extra.as_object().unwrap() {
            settings[key] = value.clone();
        }
        fs::write(&config, settings.to_string()).unwrap();
        let (model, stderr) = started_model(&server, home.path(), workspace.path(), &args);
        assert_eq!(model, expected, "{extra} {args:?}");
        assert_eq!(stderr, "", "{extra} {args:?}");
    }
    assert_eq!(fs::read_to_string(state).unwrap(), LAST_MODEL);
}

#[test]
fn the_last_switched_model_works_when_the_built_in_default_is_ambiguous() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let mut settings = gateway_settings(&server);
    for provider in ["gateway", "second"] {
        settings["providers"][provider]["models"]["gpt-4o-mini"] = json!({});
    }
    fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
    fs::write(home.path().join("state.json"), LAST_MODEL).unwrap();
    let (model, stderr) = started_model(&server, home.path(), workspace.path(), &[]);
    assert_eq!(
        (model, stderr.as_str()),
        (json!("coder-id"), ""),
        "{stderr}"
    );
}

/// 没有默认模型，也没有上次切换的模型。
#[test]
fn without_a_default_the_first_usable_model_is_used() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let provider = |models: Value, extra: Value| {
        let mut provider = json!({"baseUrl": server.url, "models": models});
        for (key, value) in extra.as_object().unwrap() {
            provider[key] = value.clone();
        }
        provider
    };
    let unsupported = provider(json!({"a": {}}), json!({"api": "unknown-api"}));
    let keyless = provider(json!({"b": {}}), json!({"apiKeyEnv": "AHX_TEST_UNSET_KEY"}));
    let ready = provider(json!({"c": {}, "d": {}}), json!({}));
    for (providers, args, expected) in [
        (
            json!({"p1": unsupported, "p2": keyless, "p3": ready}),
            vec![],
            "c",
        ),
        // 都取不到密钥时照样用它，报错会说明缺什么。
        (json!({"p1": unsupported, "p2": keyless}), vec![], "b"),
        (
            json!({"p2": keyless, "p3": ready}),
            vec!["--provider", "p2"],
            "b",
        ),
        // 一个能用的都没有，才用内置的。
        (json!({"p1": unsupported}), vec![], "gpt-4o-mini"),
        (json!({}), vec![], "gpt-4o-mini"),
    ] {
        let settings = json!({"baseUrl": server.url, "providers": providers});
        fs::write(home.path().join("settings.json"), settings.to_string()).unwrap();
        let (model, stderr) = started_model(&server, home.path(), workspace.path(), &args);
        assert_eq!(
            (model, stderr.as_str()),
            (json!(expected), ""),
            "{settings}"
        );
    }
}

#[test]
fn an_unusable_last_model_is_reported_unless_the_session_has_its_own() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let settings = gateway_settings(&server).to_string();
    fs::write(home.path().join("settings.json"), settings).unwrap();
    let start = |args: &[&str]| started_model(&server, home.path(), workspace.path(), args);
    assert_eq!(start(&["--model", "other"]).0, "other-id");

    for (state, reason) in [
        ("{", "state.json"),
        (
            r#"{"lastModel": {"provider": "gateway", "model": "gone"}}"#,
            "gateway/gone 已不在配置里",
        ),
    ] {
        fs::write(home.path().join("state.json"), state).unwrap();
        assert_eq!(
            start(&["--continue"]),
            (json!("other-id"), String::new()),
            "{state}"
        );
        let (model, stderr) = start(&["--no-session"]);
        assert_eq!(model, "alpha-id", "{state}");
        assert!(
            stderr.starts_with("Warning: 无法沿用上次的模型："),
            "{stderr}"
        );
        assert!(
            stderr.ends_with("；改用 gateway/alpha-id，可用 /model 重新选择\n"),
            "{stderr}"
        );
        assert!(stderr.contains(reason), "{stderr}");
    }
}

/// 例如把 `gateway` 改名，或者把几个 provider 并成一个。
#[test]
fn sessions_and_the_last_model_are_found_after_the_provider_is_renamed() {
    let server = MockServer::start(Scenario::Success);
    let (home, workspace) = layout();
    let write = |name: &str, value: &Value| {
        fs::write(home.path().join(name), value.to_string()).unwrap();
    };
    let start = |args: &[&str]| started_model(&server, home.path(), workspace.path(), args);
    write("settings.json", &gateway_settings(&server));
    assert_eq!(start(&["--model", "other"]).0, "other-id");

    let mut settings = gateway_settings(&server);
    let gateway = settings["providers"]["gateway"].take();
    settings["providers"] = json!({ "merged": gateway });
    write("settings.json", &settings);
    assert_eq!(
        start(&["--continue"]),
        (
            json!("other-id"),
            "Warning: 会话使用的模型 gateway/other-id 不在配置里，改用 merged/other-id\n".into()
        )
    );
    // 新的回复记着新的名字，不再提示。
    assert_eq!(start(&["--continue"]), (json!("other-id"), String::new()));

    let last = json!({"provider": "gateway", "model": "coder", "id": "coder-id"});
    write("state.json", &json!({ "lastModel": last }));
    assert_eq!(start(&["--no-session"]), (json!("coder-id"), String::new()));

    // 哪里都没有了，用现在的默认模型。
    let models = settings["providers"]["merged"]["models"].as_object_mut();
    models.unwrap().remove("other");
    write("settings.json", &settings);
    assert_eq!(
        start(&["--continue"]),
        (
            json!("coder-id"),
            "Warning: 会话使用的模型 merged/other-id 不在配置里，改用 merged/coder-id\n".into()
        )
    );
}

/// 目标跑到底才退出：标准输出只有最后一条回复，没达成时退出码不是 0，标准错误里写着原因。
#[test]
fn print_mode_runs_a_goal_to_its_end() {
    let server = MockServer::start(Scenario::Goal);
    let (home, workspace) = layout();
    let run = |args: &[&str]| {
        let output = invoke(&server, home.path(), workspace.path(), args, None);
        let text = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
        (
            output.status.code().unwrap(),
            text(output.stdout),
            text(output.stderr),
        )
    };
    let done = |code: i32, stdout: &str| (code, stdout.to_owned(), String::new());

    // 做一轮，没达成，再做一轮，达成，复核。
    assert_eq!(run(&["-p", "/goal both halves"]), done(0, "turn 3\n"));
    assert_eq!(server.requests().len(), 5);
    assert_eq!(run(&["-c", "-p", "/goal"]), done(0, "没有目标\n"));

    let (code, stdout, stderr) = run(&["-p", "/goal limit"]);
    assert_eq!((code, stdout.as_str()), (1, "turn 6\n"));
    assert_eq!(stderr, "目标没有达成：1 turn is up\n");
    // 上次的结局不算到这次头上。
    assert_eq!(run(&["-c", "-p", "hello"]), done(0, "turn 8\n"));

    // 停下来的，续接之后还在，说句话就接着跑；去掉之后不再回来。
    let (code, _, stderr) = run(&["-p", "/goal garbage"]);
    assert_eq!(code, 1);
    assert_eq!(stderr, "目标没有达成：the check gave no usable answer\n");
    let known = server.requests().len();
    let (code, stdout, _) = run(&["-c", "-p", "/goal"]);
    assert_eq!(code, 0);
    assert!(
        stdout.starts_with("garbage\nPaused: the check gave no usable answer\n0 turns · "),
        "{stdout}"
    );
    assert_eq!(server.requests().len(), known);
    assert_eq!(run(&["-c", "-p", "go on"]).0, 1);
    assert_eq!(server.requests().len(), known + 3);

    // 复制出来的会话不带目标。
    let file = session_files(home.path()).pop().unwrap();
    let copied = run(&["--fork", file.to_str().unwrap(), "-p", "hello"]);
    assert_eq!((copied.0, copied.2.as_str()), (0, ""));
    assert_eq!(server.requests().len(), known + 4);

    let session = ["--session", file.to_str().unwrap(), "-p"];
    let with = |text| [&session[..], &[text]].concat();
    assert_eq!(run(&with("/goal clear")), done(0, "已去掉目标：garbage\n"));
    assert_eq!(run(&with("/goal clear")), done(0, "没有目标\n"));
    assert_eq!(run(&with("hello")).0, 0);

    let (code, stdout, stderr) = run(&["-p", &format!("/goal {}", "x".repeat(8_001))]);
    assert_eq!((code, stdout.as_str()), (1, ""));
    assert!(stderr.contains("8001 characters"), "{stderr}");
}

/// JSON 模式里，目标的每条记录都是一条消息，退出码照旧只看有没有被中断。
#[test]
fn json_mode_reports_the_checks_of_a_goal() {
    let server = MockServer::start(Scenario::Goal);
    let (home, workspace) = layout();
    let args = ["--mode", "json", "/goal both halves"];
    let output = invoke(&server, home.path(), workspace.path(), &args, None);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stderr.is_empty());
    let records = output_json(&output.stdout);
    let ended = records
        .iter()
        .filter(|record| record["type"] == "message_end");
    let events: Vec<_> = ended
        .filter_map(|record| record["message"]["details"]["event"].as_str())
        .collect();
    assert_eq!(events, ["set", "not_yet", "met"]);
    let agent_ends = records
        .iter()
        .filter(|record| record["type"] == "agent_end");
    assert_eq!(agent_ends.count(), 1);
}
