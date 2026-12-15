use crate::{Catalog, Settings, Tuning};

pub(crate) fn catalog() -> Catalog {
    Catalog::new(settings(), Tuning::default())
}

/// 三个模型：两个可运行（同一 provider），一个协议不支持。地址不可达，只用于构造。
pub(crate) fn settings() -> Settings {
    toml::from_str(
        r#"
            default_model = "glm"
            [providers.compat]
            api = "openai-completions"
            base_url = "http://compat.invalid/v1"
            api_key_env = "AHX_TEST_KEY_THAT_IS_NEVER_SET"
            [providers.messages]
            api = "anthropic-messages"
            base_url = "http://messages.invalid"
            [models.glm]
            name = "GLM-5.4"
            provider = "compat"
            model = "glm-5.4"
            [models.flash]
            name = "GLM 5.3 Flash"
            provider = "compat"
            model = "glm-5.3-flash"
            temperature = 0.3
            [models.opus]
            name = "Claude Opus 5.5"
            provider = "messages"
            model = "claude-opus-5-5"
            "#,
    )
    .unwrap()
}
