//! 带样式文字的排版：换行、截断、Markdown、代码高亮和 diff。输出都是定宽终端行。

mod diff;
mod highlight;
mod markdown;
mod plain;
#[cfg(test)]
mod tests;
mod wrap;

pub(crate) use diff::render as render_diff;
pub(crate) use highlight::{Highlighter, language_of, warm_up};
pub(crate) use markdown::{Format, Markdown};
pub(crate) use plain::plain;
use wrap::wrap_hanging;
pub(crate) use wrap::{
    breaks_anywhere, clip_path, line_width, truncate, width, wrap, wrap_anywhere, wrap_spans,
};
