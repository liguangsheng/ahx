//! 配置目录里由 ahx 自己维护的 JSON 文件，例如 trust.json 和 state.json。

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::Path,
};

/// 文件不存在时返回默认值。
pub(crate) fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(text) => {
            serde_json::from_str(&text).with_context(|| format!("解析 {} 失败", path.display()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error).with_context(|| format!("读取 {} 失败", path.display())),
    }
}

/// 先写同目录临时文件再替换：中途失败不会留下半个文件。权限为 0600。
pub(crate) fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .with_context(|| format!("{} 没有上级目录", path.display()))?;
    fs::create_dir_all(parent).with_context(|| format!("创建 {} 失败", parent.display()))?;

    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer_pretty(&mut file, value)?;
    file.write_all(b"\n")?;
    file.persist(path)
        .map_err(|error| error.error)
        .with_context(|| format!("写入 {} 失败", path.display()))?;
    Ok(())
}
