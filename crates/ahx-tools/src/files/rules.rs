use ahx_core::SessionId;
use std::path::Path;

/// 有些文件另有规矩，例如持久记忆：读到很久以前写的要提醒，没读过的不能整个覆盖，写进去时补上时间。
/// 由宿主交给 [`FileTools`](super::FileTools)；哪些文件归它管由它自己认，路径都是绝对的。
pub trait FileRules: Send + Sync {
    /// 模型读了一个文本文件；`text` 是全文，只读了一部分时为 None。返回的话接在结果后面。
    fn on_read(&self, session: SessionId, path: &Path, text: Option<&str>) -> Option<String>;

    /// 模型要把文件写成 `text`；`whole` 表示整个覆盖，不是只换其中几处。这时文件还没有动。
    /// 不归它管时返回 `Ok(None)`，照原样写；`Err` 是不让写的理由，模型会看到。
    fn on_write(
        &self,
        session: SessionId,
        path: &Path,
        text: &str,
        whole: bool,
    ) -> Result<Option<Revision>, String>;
}

/// 实际写进去的内容，和接在结果后面的话。
pub struct Revision {
    pub text: String,
    pub remark: Option<String>,
}

/// 说明接在结果后面，写法同其他的提示，例如 `[3 more lines in file. …]`。
pub(super) fn remarked(result: String, remark: Option<String>) -> String {
    match remark {
        Some(remark) => format!("{result}\n\n[{remark}]"),
        None => result,
    }
}
