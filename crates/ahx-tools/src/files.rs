mod driver;
mod edit_diff;
mod search;
mod tools;

use ahx_core::Tool;
use driver::Workspace;
use std::{io, path::Path, sync::Arc};
use tools::{Action, FileTool};

/// 文件工具：ls、read、grep、find、write、edit，名字同 Pi。工具选择由宿主决定。
pub struct FileTools {
    workspace: Arc<Workspace>,
}

impl FileTools {
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        Ok(Self {
            workspace: Arc::new(Workspace::open(root.as_ref())?),
        })
    }

    pub fn root(&self) -> &Path {
        self.workspace.root()
    }

    pub fn tools(&self) -> Vec<Box<dyn Tool>> {
        [
            Action::List,
            Action::Read,
            Action::Search,
            Action::Write,
            Action::Edit,
            Action::Find,
        ]
        .into_iter()
        .map(|action| Box::new(FileTool::new(action, Arc::clone(&self.workspace))) as Box<dyn Tool>)
        .collect()
    }
}
