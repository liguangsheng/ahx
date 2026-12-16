mod accumulator;
mod driver;
mod tools;
mod truncate;

use ahx_core::{Plugin, PluginManifest, Tool};
use std::path::PathBuf;
use tools::BashTool;

/// 提供 `bash` 工具，名字同 Pi。是否声明给模型由宿主的工具选择决定。
pub struct ShellPlugin {
    shell_path: Option<PathBuf>,
    command_prefix: Option<String>,
}

impl ShellPlugin {
    pub fn new(shell_path: Option<PathBuf>, command_prefix: Option<String>) -> Self {
        Self {
            shell_path,
            command_prefix,
        }
    }
}

impl Default for ShellPlugin {
    fn default() -> Self {
        Self::new(None, None)
    }
}

impl Plugin for ShellPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest {
            name: "shell".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            description: "Shell commands".into(),
        }
    }

    fn tools(&self) -> Vec<Box<dyn Tool>> {
        vec![Box::new(BashTool::new(
            self.shell_path.clone(),
            self.command_prefix.clone(),
        ))]
    }
}
