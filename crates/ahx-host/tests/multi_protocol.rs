use ahx_host::{
    CancellationToken, StartupOptions, TrustDecider, TrustDecision, TrustPrompt, TurnEndReason,
    async_trait, prepare,
};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc::{self, Receiver, Sender},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tempfile::tempdir;

#[derive(Clone, Copy)]
enum Protocol {
    Completions,
    Anthropic,
    Responses,
    Google,
}

struct Captured {
    request_line: String,
    headers: String,
    body: Value,
}

struct MockEndpoint {
    url: String,
    receiver: Receiver<Captured>,
    thread: Option<JoinHandle<()>>,
}

impl MockEndpoint {
    fn start(protocol: Protocol, expected_requests: usize) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let (sender, receiver) = mpsc::channel();
        let thread = thread::spawn(move || {
            for _ in 0..expected_requests {
                let deadline = Instant::now() + Duration::from_secs(5);
                let (stream, _) = loop {
                    match listener.accept() {
                        Ok(connection) => break connection,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("mock endpoint accept failed: {error}"),
                    }
                };
                serve(stream, protocol, &sender);
            }
        });
        let root = format!("http://{address}");
        let url = match protocol {
            Protocol::Completions | Protocol::Responses => format!("{root}/v1"),
            Protocol::Anthropic => root,
            Protocol::Google => format!("{root}/v1beta"),
        };
        Self {
            url,
            receiver,
            thread: Some(thread),
        }
    }

    fn take(&self) -> Captured {
        self.receiver.recv_timeout(Duration::from_secs(5)).unwrap()
    }
}

impl Drop for MockEndpoint {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(mut stream: TcpStream, protocol: Protocol, sender: &Sender<Captured>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    reader.read_line(&mut request_line).unwrap();
    let mut headers = String::new();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse().unwrap();
        }
        headers.push_str(&line);
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body).unwrap();
    sender
        .send(Captured {
            request_line: request_line.trim().to_owned(),
            headers,
            body: serde_json::from_slice(&body).unwrap(),
        })
        .unwrap();
    let response = match protocol {
        Protocol::Completions => completions_sse(),
        Protocol::Anthropic => anthropic_sse(),
        Protocol::Responses => responses_sse(),
        Protocol::Google => google_sse(),
    };
    write!(stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        response.len()).unwrap();
    stream.write_all(response.as_bytes()).unwrap();
}

fn completions_sse() -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({
            "choices":[{"index":0,"delta":{"content":"reply-openai"},"finish_reason":"stop"}],
            "usage":{"prompt_tokens":4,"completion_tokens":2,"total_tokens":6}
        })
    )
}

fn anthropic_sse() -> String {
    let events = [
        json!({"type":"message_start","message":{"id":"msg","type":"message","role":"assistant","model":"claude-fixture","content":[],"stop_reason":null,"usage":{"input_tokens":4,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"reply-anthropic"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ];
    events
        .iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect()
}

fn responses_sse() -> String {
    let events = [
        json!({"type":"response.created","response":{"id":"resp-e2e","status":"in_progress"}}),
        json!({"type":"response.output_item.added","output_index":0,"item":{"id":"msg-e2e","type":"message","role":"assistant","content":[]}}),
        json!({"type":"response.output_text.delta","output_index":0,"item_id":"msg-e2e","delta":"reply-responses"}),
        json!({"type":"response.output_item.done","output_index":0,"item":{"id":"msg-e2e","type":"message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":"reply-responses","annotations":[]}]}}),
        json!({"type":"response.completed","response":{"id":"resp-e2e","status":"completed","output":[{"id":"msg-e2e","type":"message","role":"assistant","status":"completed","phase":"final_answer","content":[{"type":"output_text","text":"reply-responses","annotations":[]}]}],"usage":{"input_tokens":4,"output_tokens":2,"total_tokens":6,"input_tokens_details":{"cached_tokens":0}}}}),
    ];
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect::<String>()
        + "data: [DONE]\n\n"
}

fn google_sse() -> String {
    let events = [
        json!({"candidates":[{"index":0,"content":{"role":"model","parts":[{"text":"reply-google"}]}}]}),
        json!({"candidates":[{"index":0,"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":4,"candidatesTokenCount":2,"totalTokenCount":6}}),
    ];
    events
        .iter()
        .map(|event| format!("data: {event}\n\n"))
        .collect()
}

struct NoProjectTrust;

#[async_trait]
impl TrustDecider for NoProjectTrust {
    async fn decide(&mut self, _: TrustPrompt) -> anyhow::Result<TrustDecision> {
        panic!("test settings have no project prompt files")
    }
}

fn settings(
    completions: &MockEndpoint,
    anthropic: &MockEndpoint,
    responses: &MockEndpoint,
    google: &MockEndpoint,
) -> String {
    json!({
        "defaultProvider": "openai",
        "defaultModel": "openai",
        "providers": {
            "openai": {
                "api": "openai-completions",
                "baseUrl": completions.url,
                "apiKey": "fixture-key"
            },
            "anthropic": {
                "api": "anthropic-messages",
                "baseUrl": anthropic.url,
                "apiKey": "fixture-key"
            },
            "responses": {
                "api": "openai-responses",
                "baseUrl": responses.url,
                "apiKey": "fixture-key"
            },
            "google": {
                "api": "google-generative-ai",
                "baseUrl": google.url,
                "apiKey": "fixture-key"
            }
        },
        "models": {
            "openai": { "provider": "openai", "model": "gpt-fixture" },
            "anthropic": { "provider": "anthropic", "model": "claude-fixture" },
            "responses": { "provider": "responses", "model": "gpt-responses-fixture" },
            "google": {
                "provider": "google",
                "model": "gemini-3-flash-preview",
                "reasoning": true
            }
        }
    })
    .to_string()
}

fn assert_header(captured: &Captured, name: &str, expected: &str) {
    let values: Vec<_> = captured
        .headers
        .lines()
        .filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.trim())
        .collect();
    assert_eq!(values, [expected], "Header {name}");
}

#[tokio::test]
async fn settings_headers_override_defaults_across_protocols_and_model_switches() {
    let endpoints = [
        (
            "openai",
            "openai-completions",
            "Authorization",
            MockEndpoint::start(Protocol::Completions, 2),
        ),
        (
            "anthropic",
            "anthropic-messages",
            "X-Api-Key",
            MockEndpoint::start(Protocol::Anthropic, 1),
        ),
        (
            "responses",
            "openai-responses",
            "Authorization",
            MockEndpoint::start(Protocol::Responses, 1),
        ),
        (
            "google",
            "google-generative-ai",
            "X-Goog-Api-Key",
            MockEndpoint::start(Protocol::Google, 1),
        ),
    ];
    let mut providers = serde_json::Map::new();
    for (provider, api, auth_header, endpoint) in &endpoints {
        let mut provider_settings = json!({
            "api": api,
            "baseUrl": endpoint.url,
            "apiKey": "built-in-key",
            "headers": {
                "x-order": "provider",
                "X-Provider-Order": "provider"
            },
            "models": {
                "selected": {
                    "model": "fixture-model",
                    "headers": {
                        "X-ORDER": "model",
                        "X-Model": provider,
                        "Anthropic-Version": "2099-01-01",
                        "Anthropic-Dangerous-Direct-Browser-Access": "false",
                        "X-Client-Request-Id": "configured-session"
                    }
                }
            }
        });
        provider_settings["headers"][*auth_header] = json!("provider-key");
        provider_settings["models"]["selected"]["headers"][auth_header.to_ascii_lowercase()] =
            json!(format!("override-{provider}"));
        providers.insert((*provider).into(), provider_settings);
    }
    let settings_root = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let config = settings_root.path().join("settings.json");
    fs::write(
        &config,
        json!({
            "defaultProvider": "openai",
            "defaultModel": "selected",
            "headers": {
                "X-Global": "global",
                "X-Order": "global",
                "x-provider-order": "global",
                "Content-Type": "application/ahx+json",
                "Accept": "application/vnd.ahx+json"
            },
            "providers": providers
        })
        .to_string(),
    )
    .unwrap();
    let mut prepared = prepare(
        StartupOptions {
            home: Some(settings_root.path().to_path_buf()),
            config_path: Some(config),
            workspace: Some(workspace.path().to_path_buf()),
            no_session: true,
            no_tools: true,
            no_context_files: true,
            ..StartupOptions::default()
        },
        &mut NoProjectTrust,
    )
    .await
    .unwrap()
    .unwrap();

    for (turn, index) in [0, 1, 2, 3, 0].into_iter().enumerate() {
        let (provider, _, auth_header, endpoint) = &endpoints[index];
        if turn > 0 {
            let model = format!("{provider}/fixture-model");
            let index = prepared.catalog.exact(&model).unwrap();
            let switch = prepared.catalog.connect(index).unwrap();
            prepared
                .agent
                .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
        }
        let result = prepared
            .agent
            .run_turn("hi", CancellationToken::new(), |_| {})
            .await;
        assert_eq!(
            result.end_reason,
            TurnEndReason::Completed,
            "{provider}: {}",
            result.response
        );
        let captured = endpoint.take();
        assert_header(&captured, "x-global", "global");
        assert_header(&captured, "x-order", "model");
        assert_header(&captured, "x-provider-order", "provider");
        assert_header(&captured, "x-model", provider);
        assert_header(&captured, "content-type", "application/ahx+json");
        assert_header(&captured, "accept", "application/vnd.ahx+json");
        assert_header(&captured, auth_header, &format!("override-{provider}"));
        assert_header(&captured, "anthropic-version", "2099-01-01");
        assert_header(
            &captured,
            "anthropic-dangerous-direct-browser-access",
            "false",
        );
        assert_header(&captured, "x-client-request-id", "configured-session");
        assert!(!captured.headers.contains("built-in-key"));
        assert!(!captured.headers.contains("provider-key"));
    }
}

#[tokio::test]
async fn authentication_headers_work_without_a_separate_api_key() {
    for (protocol, api, auth_header) in [
        (Protocol::Completions, "openai-completions", "Authorization"),
        (Protocol::Responses, "openai-responses", "Authorization"),
        (Protocol::Anthropic, "anthropic-messages", "X-Api-Key"),
        (Protocol::Anthropic, "anthropic-messages", "Authorization"),
        (Protocol::Google, "google-generative-ai", "X-Goog-Api-Key"),
        (Protocol::Google, "google-generative-ai", "Authorization"),
    ] {
        let endpoint = MockEndpoint::start(protocol, 1);
        let settings_root = tempdir().unwrap();
        let workspace = tempdir().unwrap();
        let config = settings_root.path().join("settings.json");
        fs::write(
            &config,
            json!({
                "defaultProvider": "test",
                "headers": {(auth_header): "header-only-key"},
                "providers": {"test": {"api": api, "baseUrl": endpoint.url}}
            })
            .to_string(),
        )
        .unwrap();
        let mut prepared = prepare(
            StartupOptions {
                home: Some(settings_root.path().to_path_buf()),
                config_path: Some(config),
                workspace: Some(workspace.path().to_path_buf()),
                no_session: true,
                no_tools: true,
                no_context_files: true,
                ..StartupOptions::default()
            },
            &mut NoProjectTrust,
        )
        .await
        .unwrap()
        .unwrap();
        let result = prepared
            .agent
            .run_turn("hi", CancellationToken::new(), |_| {})
            .await;
        assert_eq!(
            result.end_reason,
            TurnEndReason::Completed,
            "{api} with {auth_header}: {}",
            result.response
        );
        assert_header(&endpoint.take(), auth_header, "header-only-key");
    }
}

#[tokio::test]
async fn developer_prompt_tracks_current_model_after_switch_and_resume() {
    let endpoint = MockEndpoint::start(Protocol::Responses, 3);
    let settings_root = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let config = settings_root.path().join("settings.json");
    fs::write(
        &config,
        json!({
            "defaultProvider": "gateway",
            "defaultModel": "first",
            "providers": {"gateway": {
                "api": "openai-responses",
                "baseUrl": endpoint.url,
                "compat": {"supportsDeveloperRole": false},
                "models": {
                    "first": {"name": "First Model", "model": "first-id", "reasoning": true},
                    "second": {
                        "name": "Second Model", "model": "second-id", "reasoning": true,
                        "compat": {"supportsDeveloperRole": true}
                    }
                }
            }}
        })
        .to_string(),
    )
    .unwrap();
    let mut options = StartupOptions {
        home: Some(settings_root.path().to_path_buf()),
        config_path: Some(config),
        workspace: Some(workspace.path().to_path_buf()),
        session_dir: Some(settings_root.path().join("sessions")),
        system_prompt: Some("CUSTOM PREAMBLE".into()),
        append_system_prompt: vec![String::new()],
        no_tools: true,
        no_context_files: true,
        ..StartupOptions::default()
    };
    let mut prepared = prepare(options.clone(), &mut NoProjectTrust)
        .await
        .unwrap()
        .unwrap();
    let session_path = prepared.session_log.path().unwrap().to_path_buf();
    for (alias, name, id, role) in [
        ("first", "First Model", "first-id", "system"),
        ("second", "Second Model", "second-id", "developer"),
    ] {
        if alias == "second" {
            let index = prepared.catalog.exact(alias).unwrap();
            let switch = prepared.catalog.connect(index).unwrap();
            prepared
                .agent
                .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
            prepared.catalog.entries()[index].record(&mut prepared.agent);
        }
        let result = prepared
            .agent
            .run_turn("hi", CancellationToken::new(), |_| {})
            .await;
        assert_eq!(result.end_reason, TurnEndReason::Completed);
        let request = endpoint.take().body;
        assert_eq!(request["model"], id);
        assert_eq!(request["input"][0]["role"], role);
        let text = request["input"][0]["content"].as_str().unwrap();
        assert_eq!(
            text,
            format!(
                "CUSTOM PREAMBLE\n\n<model>\nYou are powered by the model {name} (id: {id}, provider: gateway).\n</model>\n\n<cwd>\n{}\n</cwd>",
                workspace.path().display()
            )
        );
    }
    drop(prepared);
    options.session = Some(session_path.display().to_string());
    let mut resumed = prepare(options, &mut NoProjectTrust)
        .await
        .unwrap()
        .unwrap();
    let result = resumed
        .agent
        .run_turn("continue", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    let request = endpoint.take().body;
    assert_eq!(request["model"], "second-id");
    assert_eq!(request["input"][0]["role"], "developer");
    let text = request["input"][0]["content"].as_str().unwrap();
    assert!(text.contains("Second Model (id: second-id, provider: gateway)"));
    assert!(!text.contains("First Model"));
    assert_eq!(text.matches("<model>").count(), 1);
    assert_eq!(
        request["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["role"] == "developer")
            .count(),
        1
    );
}

#[tokio::test]
async fn responses_developer_request_contains_tools_skills_and_model_sections() {
    let endpoint = MockEndpoint::start(Protocol::Responses, 1);
    let root = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let config = root.path().join("settings.json");
    let skill = root.path().join("SKILL.md");
    fs::write(
        &skill,
        "---\nname: inspect\ndescription: Inspect a workspace\n---\nPRIVATE SKILL BODY\n",
    )
    .unwrap();
    fs::write(
        &config,
        json!({
            "defaultProvider": "gateway",
            "defaultModel": "reasoner",
            "providers": {"gateway": {
                "api": "openai-responses",
                "baseUrl": endpoint.url,
                "models": {"reasoner": {"model": "gpt-fixture", "reasoning": true}}
            }}
        })
        .to_string(),
    )
    .unwrap();
    let mut prepared = prepare(
        StartupOptions {
            home: Some(root.path().to_path_buf()),
            config_path: Some(config),
            workspace: Some(workspace.path().to_path_buf()),
            system_prompt: Some(String::new()),
            skills: vec![skill.clone()],
            no_skills: true,
            no_session: true,
            no_context_files: true,
            ..StartupOptions::default()
        },
        &mut NoProjectTrust,
    )
    .await
    .unwrap()
    .unwrap();
    let result = prepared
        .agent
        .run_turn("inspect", CancellationToken::new(), |_| {})
        .await;
    assert_eq!(result.end_reason, TurnEndReason::Completed);
    let request = endpoint.take().body;
    assert_eq!(request["input"][0]["role"], "developer");
    let prompt = request["input"][0]["content"].as_str().unwrap();
    let mut previous = 0;
    for section in ["<tools>", "<rules>", "<skills>", "<model>", "<cwd>"] {
        let position = prompt
            .find(section)
            .unwrap_or_else(|| panic!("missing {section}"));
        assert!(position >= previous, "{section} out of order");
        previous = position;
    }
    for tool in ["read", "bash", "edit", "write"] {
        assert!(prompt.contains(&format!("- {tool}:")));
        assert!(
            request["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["name"] == tool)
        );
    }
    assert!(prompt.contains("<name>inspect</name>"));
    assert!(prompt.contains(&format!("<location>{}</location>", skill.display())));
    assert!(!prompt.contains("PRIVATE SKILL BODY"));
}

#[tokio::test]
async fn one_agent_session_switches_across_all_four_protocol_adapters() {
    let completions = MockEndpoint::start(Protocol::Completions, 2);
    let anthropic = MockEndpoint::start(Protocol::Anthropic, 1);
    let responses = MockEndpoint::start(Protocol::Responses, 1);
    let google = MockEndpoint::start(Protocol::Google, 1);
    let settings_root = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let config = settings_root.path().join("settings.json");
    fs::write(
        &config,
        settings(&completions, &anthropic, &responses, &google),
    )
    .unwrap();
    let mut trust = NoProjectTrust;
    let mut prepared = prepare(
        StartupOptions {
            home: Some(settings_root.path().to_path_buf()),
            config_path: Some(config),
            workspace: Some(workspace.path().to_path_buf()),
            system_prompt: Some("multi-protocol-system".into()),
            no_session: true,
            ..StartupOptions::default()
        },
        &mut trust,
    )
    .await
    .unwrap()
    .unwrap();

    let session_id = prepared.agent.session_id();
    let sequence = [
        ("openai", "gpt-fixture", "question-1", "reply-openai"),
        (
            "anthropic",
            "claude-fixture",
            "question-2",
            "reply-anthropic",
        ),
        (
            "responses",
            "gpt-responses-fixture",
            "question-3",
            "reply-responses",
        ),
        (
            "google",
            "gemini-3-flash-preview",
            "question-4",
            "reply-google",
        ),
        ("openai", "gpt-fixture", "question-5", "reply-openai"),
    ];
    for (provider, model, question, expected_reply) in sequence {
        let index = prepared.catalog.exact(&format!("{provider}/{model}"));
        let index = index.unwrap();
        let switch = prepared.catalog.connect(index).unwrap();
        prepared
            .agent
            .set_model(switch.model, switch.temperature, switch.max_tool_rounds);
        prepared.catalog.entries()[index].record(&mut prepared.agent);
        let result = prepared
            .agent
            .run_turn(question, CancellationToken::new(), |_| {})
            .await;
        assert_eq!(result.end_reason, TurnEndReason::Completed);
        assert_eq!(result.response, expected_reply);
    }

    assert_eq!(prepared.agent.session_id(), session_id);

    let first_openai = completions.take();
    assert_eq!(
        first_openai.request_line,
        "POST /v1/chat/completions HTTP/1.1"
    );
    assert_eq!(first_openai.body["model"], "gpt-fixture");
    assert_eq!(first_openai.body["messages"][0]["role"], "system");
    assert!(
        first_openai.body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .starts_with("multi-protocol-system")
    );
    assert_eq!(first_openai.body["messages"].as_array().unwrap().len(), 2);

    let anthropic = anthropic.take();
    assert_eq!(
        anthropic.request_line,
        "POST /v1/messages?beta=true HTTP/1.1"
    );
    assert!(
        anthropic
            .headers
            .to_ascii_lowercase()
            .contains("x-api-key: fixture-key")
    );
    assert!(
        anthropic.body["system"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("multi-protocol-system")
    );
    assert_eq!(anthropic.body["messages"].as_array().unwrap().len(), 3);
    assert!(
        anthropic.body["messages"]
            .to_string()
            .contains("question-2")
    );

    let responses = responses.take();
    assert_eq!(responses.request_line, "POST /v1/responses HTTP/1.1");
    assert_eq!(responses.body["store"], false);
    assert!(
        responses.body["input"]
            .to_string()
            .contains("multi-protocol-system")
    );
    assert!(responses.body["input"].to_string().contains("question-3"));
    assert!(
        responses.body["input"]
            .to_string()
            .contains("reply-anthropic")
    );

    let google = google.take();
    assert_eq!(
        google.request_line,
        "POST /v1beta/models/gemini-3-flash-preview:streamGenerateContent?alt=sse HTTP/1.1"
    );
    assert!(
        google
            .headers
            .to_ascii_lowercase()
            .contains("x-goog-api-key: fixture-key")
    );
    assert!(
        google.body["systemInstruction"]["parts"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("multi-protocol-system")
    );
    assert!(google.body["contents"].to_string().contains("question-4"));

    let final_openai = completions.take();
    let messages = final_openai.body["messages"].as_array().unwrap();
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "assistant")
            .count(),
        4
    );
    assert_eq!(
        messages
            .iter()
            .filter(|message| message["role"] == "user")
            .count(),
        5
    );
    assert!(
        final_openai.body["messages"]
            .to_string()
            .contains("question-5")
    );
    for prior in [
        "reply-openai",
        "reply-anthropic",
        "reply-responses",
        "reply-google",
    ] {
        assert!(final_openai.body["messages"].to_string().contains(prior));
    }
}
