use crate::app::App;
use ahx_core::{
    Agent, AgentConfig, CompletionRequest, Model, ModelError, TextSink, ToolRegistry, async_trait,
};
use ahx_host::{ModelCatalog, StartupOptions, TrustDecider, TrustDecision, TrustPrompt, prepare};
use anyhow::Result;
use std::{fs, time::Duration};
use tempfile::tempdir;

struct IdleModel;

#[async_trait]
impl Model for IdleModel {
    fn name(&self) -> &str {
        "test-model"
    }

    async fn complete(
        &self,
        _: CompletionRequest<'_>,
        _: &mut TextSink<'_>,
    ) -> Result<ahx_host::AssistantMessage, ModelError> {
        std::future::pending().await
    }
}

struct NoTrust;

#[async_trait]
impl TrustDecider for NoTrust {
    async fn decide(&mut self, _: TrustPrompt) -> Result<TrustDecision> {
        panic!("test catalog has no project prompt files")
    }
}

pub(crate) fn app() -> App {
    let mut app = App::new(
        Agent::new(IdleModel, ToolRegistry::new(), AgentConfig::default()),
        "/workspace/ahx".into(),
        true,
    );
    app.motion.now = Duration::from_secs(1);
    app
}

pub(crate) async fn catalog() -> ModelCatalog {
    catalog_from_settings(
        r#"{
    "defaultModel": "glm",
    "providers": {
        "compat": {
            "api": "openai-completions",
            "baseUrl": "http://compat.invalid/v1",
            "apiKeyEnv": "AHX_TEST_KEY_THAT_IS_NEVER_SET"
        },
        "messages": {
            "api": "anthropic-messages",
            "baseUrl": "http://messages.invalid"
        }
    },
    "models": {
        "glm": {
            "name": "GLM-5.4",
            "provider": "compat",
            "model": "glm-5.4"
        },
        "flash": {
            "name": "GLM 5.3 Flash",
            "provider": "compat",
            "model": "glm-5.3-flash",
            "temperature": 0.3
        },
        "opus": {
            "name": "Claude Opus 5.5",
            "provider": "messages",
            "model": "claude-opus-5-5"
        }
    }
}"#,
    )
    .await
}

pub(crate) async fn catalog_from_settings(contents: &str) -> ModelCatalog {
    let root = tempdir().unwrap();
    let workspace = root.path().join("workspace");
    fs::create_dir(&workspace).unwrap();
    let config = root.path().join("settings.json");
    fs::write(&config, contents).unwrap();
    let mut decider = NoTrust;
    prepare(
        StartupOptions {
            config_path: Some(config),
            workspace: Some(workspace),
            system_prompt: Some("test-system-prompt".into()),
            append_system_prompt: vec!["test-append-prompt".into()],
            no_skills: true,
            ..StartupOptions::default()
        },
        &mut decider,
    )
    .await
    .unwrap()
    .unwrap()
    .catalog
}
