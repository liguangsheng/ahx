use crate::types::{CustomMessage, Entry, ImageContent, ToolContext, ToolDefinition};
use async_trait::async_trait;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};
use thiserror::Error;

#[derive(Clone, Debug)]
pub struct PluginManifest {
    pub name: String,
    pub version: String,
    pub description: String,
}

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid input: {0}")]
    InvalidInput(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("tool failed: {0}")]
    Failed(String),
    #[error("{0}")]
    Direct(String),
}

/// 工具在系统提示词里的说明：一行 snippet 加若干准则，同 Pi 的 promptSnippet / promptGuidelines。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolPrompt {
    pub snippet: Option<String>,
    pub guidelines: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ToolOutput {
    /// 作为 tool 消息原样交给模型，并显示在展开的工具卡片中。
    pub content: String,
    /// 图片附件；由支持视觉的 provider 编码后发给模型。
    pub images: Vec<ImageContent>,
    /// 可选结构化数据，随工具结果保存在会话中；adapter 不将它发给模型。
    pub details: Option<Value>,
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;

    fn prompt(&self) -> ToolPrompt {
        ToolPrompt::default()
    }

    /// 执行时要等用户回答。没有界面的运行方式（打印、JSON）不提供这样的工具。
    fn needs_user(&self) -> bool {
        false
    }

    async fn execute(&self, input: Value, context: ToolContext) -> Result<ToolOutput, ToolError>;
}

/// Agent 循环里插件可以插话的位置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    /// 即将请求模型。
    Request {
        /// 本轮第几次请求，从 1 起；用户插话后重新计数。
        round: usize,
        /// 上一条回复的输出 token 数；上次请求没有得到回复时为 0。
        output_tokens: u64,
        /// 上次请求之后发生过压缩：此前的工具结果已被摘要取代，隐藏的插件消息已丢弃。
        compacted: bool,
    },
}

/// 插件给界面的状态。只描述内容和语气，布局和颜色由前端决定。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginView {
    /// 状态栏里的短标签，例如 "后台 2"。
    pub status: Option<String>,
    /// 输入框上方的面板，每项一行。
    pub panel: Vec<ViewLine>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewLine {
    pub text: String,
    pub tone: Tone,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Normal,
    Active,
    Done,
    Failed,
    Muted,
}

/// 插件和它的工具共用一份内部状态。`load_branch`、`on_boundary` 在 Agent 任务上、
/// `view` 在界面线程上同步调用，只应读写内存。
pub trait Plugin: Send + Sync {
    fn manifest(&self) -> PluginManifest;

    fn tools(&self) -> Vec<Box<dyn Tool>>;

    fn system_prompt(&self) -> Option<String> {
        None
    }

    /// 从活动分支重建状态：会话开始后，以及每次切换分支后调用。
    fn load_branch(&self, _: &[Entry]) {}

    /// 返回的消息写入会话，随下一次请求发给模型。
    fn on_boundary(&self, _: &Boundary) -> Vec<CustomMessage> {
        Vec::new()
    }

    fn view(&self) -> PluginView {
        PluginView::default()
    }
}

/// 已启用的插件，按注册顺序。前端持有一份克隆，Agent 忙时也能读取界面状态。
#[derive(Clone, Default)]
pub struct Plugins(Arc<[Arc<dyn Plugin>]>);

impl From<Vec<Arc<dyn Plugin>>> for Plugins {
    fn from(plugins: Vec<Arc<dyn Plugin>>) -> Self {
        Self(plugins.into())
    }
}

impl Plugins {
    pub fn manifests(&self) -> Vec<PluginManifest> {
        self.0.iter().map(|plugin| plugin.manifest()).collect()
    }

    pub fn views(&self) -> Vec<PluginView> {
        self.0.iter().map(|plugin| plugin.view()).collect()
    }

    pub(crate) fn load_branch(&self, branch: &[Entry]) {
        for plugin in self.0.iter() {
            plugin.load_branch(branch);
        }
    }

    pub(crate) fn on_boundary(&self, boundary: &Boundary) -> Vec<CustomMessage> {
        self.0
            .iter()
            .flat_map(|plugin| plugin.on_boundary(boundary))
            .collect()
    }
}

#[derive(Debug, Error)]
pub enum RegistryError {
    #[error("plugin '{0}' is already registered")]
    DuplicatePlugin(String),
    #[error("tool '{0}' is already registered")]
    DuplicateTool(String),
    #[error("plugin name cannot be empty")]
    EmptyPluginName,
    #[error("invalid tool definition '{0}': expected [a-zA-Z0-9_-]{{1,64}} and an object schema")]
    InvalidTool(String),
}

/// 先注册全部工具，宿主再用 `retain` 按名字选择。`tools`、`definitions` 只含选中的工具，
/// `names` 记下注册过的全部名字。
#[derive(Default)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Box<dyn Tool>>,
    definitions: Vec<ToolDefinition>,
    names: Vec<String>,
    tool_prompts: BTreeMap<String, ToolPrompt>,
    manifests: Vec<PluginManifest>,
    prompts: Vec<String>,
    plugins: Vec<Registered>,
}

struct Registered {
    plugin: Arc<dyn Plugin>,
    tools: Vec<String>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册不属于插件的工具；有一个不合格就全部不注册。
    pub fn register_tools(&mut self, tools: Vec<Box<dyn Tool>>) -> Result<(), RegistryError> {
        self.add(tools).map(drop)
    }

    pub fn register_plugin(&mut self, plugin: impl Plugin + 'static) -> Result<(), RegistryError> {
        let manifest = plugin.manifest();
        if manifest.name.trim().is_empty() {
            return Err(RegistryError::EmptyPluginName);
        }
        if self.manifests.iter().any(|item| item.name == manifest.name) {
            return Err(RegistryError::DuplicatePlugin(manifest.name));
        }

        let tools = self.add(plugin.tools())?;
        if let Some(prompt) = plugin
            .system_prompt()
            .filter(|value| !value.trim().is_empty())
        {
            self.prompts.push(prompt);
        }
        self.manifests.push(manifest);
        self.plugins.push(Registered {
            plugin: Arc::new(plugin),
            tools,
        });
        Ok(())
    }

    /// 返回这一组工具的名字。
    fn add(&mut self, tools: Vec<Box<dyn Tool>>) -> Result<Vec<String>, RegistryError> {
        let mut pending = BTreeMap::new();
        let mut definitions = Vec::new();
        let mut tool_prompts = BTreeMap::new();
        for tool in tools {
            let def = tool.definition();
            let prompt = tool.prompt();
            let name = &def.name;
            if !(1..=64).contains(&name.len())
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                || def.parameters["type"] != "object"
            {
                return Err(RegistryError::InvalidTool(def.name));
            }
            // 未选中的名字也算已占用：同一个名字不能在先后两次注册里指向不同工具。
            if self.names.contains(name) || pending.insert(name.clone(), tool).is_some() {
                return Err(RegistryError::DuplicateTool(def.name));
            }
            tool_prompts.insert(def.name.clone(), prompt);
            definitions.push(def);
        }

        let names: Vec<String> = definitions.iter().map(|def| def.name.clone()).collect();
        self.tools.append(&mut pending);
        self.tool_prompts.append(&mut tool_prompts);
        self.names.extend(names.iter().cloned());
        self.definitions.extend(definitions);
        Ok(names)
    }

    /// 只保留 `order` 里的工具，并按此顺序排列定义：模型看到的 tools 数组顺序由这里决定。
    pub fn retain_ordered(&mut self, order: &[String]) {
        self.tools
            .retain(|name, _| order.iter().any(|keep| keep == name));
        self.tool_prompts
            .retain(|name, _| self.tools.contains_key(name));
        self.definitions.sort_by_key(|definition| {
            order
                .iter()
                .position(|name| name == &definition.name)
                .unwrap_or(usize::MAX)
        });
        self.definitions
            .retain(|def| self.tools.contains_key(&def.name));
    }

    /// 只保留 `keep` 返回 true 的工具。未保留的不再出现在 `definitions()` 里，`get()` 也取不到，
    /// 模型仍调用时按未知工具处理。
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.tools.retain(|name, _| keep(name));
        self.tool_prompts
            .retain(|name, _| self.tools.contains_key(name));
        self.definitions
            .retain(|def| self.tools.contains_key(&def.name));
    }

    /// 注册过的全部工具名，按注册顺序；不随 `retain` 变化，供宿主匹配和校验。
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// 选中的工具定义，按注册顺序；这就是发给模型的工具列表。
    pub fn definitions(&self) -> &[ToolDefinition] {
        &self.definitions
    }

    /// 启用的插件：至少有一个工具被选中，或者本来就不提供工具。
    pub(crate) fn active_plugins(&self) -> Plugins {
        self.plugins
            .iter()
            .filter(|item| {
                item.tools.is_empty() || item.tools.iter().any(|name| self.tools.contains_key(name))
            })
            .map(|item| Arc::clone(&item.plugin))
            .collect::<Vec<_>>()
            .into()
    }

    pub fn manifests(&self) -> &[PluginManifest] {
        &self.manifests
    }

    pub fn system_prompts(&self) -> &[String] {
        &self.prompts
    }

    /// 选中工具的提示词说明；未选中或未提供时为 None。
    pub fn tool_prompt(&self, name: &str) -> Option<&ToolPrompt> {
        self.tool_prompts.get(name)
    }

    /// 只返回选中的工具。
    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.tools.get(name).map(Box::as_ref)
    }

    pub fn len(&self) -> usize {
        self.tools.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }
}
