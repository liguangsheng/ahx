//! 内置工具：读写文件（`files`）和执行命令（`shell`），名字、参数和输出同 Pi。

mod files;
mod shell;
mod truncate;

pub use files::FileTools;
pub use shell::{BashRun, Shell, jobs};
pub use truncate::format_size;
