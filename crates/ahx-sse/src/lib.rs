//! 读服务端用 SSE 发来的回复，三个适配器共用。

pub use eventsource_stream::{Event, EventStreamError};

use eventsource_stream::Eventsource;
use futures::{Stream, TryStreamExt};
use serde_json::Value;

// README 里的例子随测试一起编译。
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

/// 错误说明用不了更多，再长的不留。
const LIMIT: usize = 64 * 1024;

/// 没有按 SSE 的格式写的 JSON 错误。
///
/// 有的网关先用注释行占住连接，这时状态码已经是 200；之后才出错，就把正文直接写在后面：
///
/// ```text
/// : waiting for the upstream
///
/// {"error":{"message":"prompt is too long"}}
/// ```
///
/// 按规范解析会丢掉这一行，看上去只是流断了。
#[derive(Default)]
pub struct Stray {
    /// 从第一个在行首的 `{` 到流的结尾；SSE 自己的行不会以它开头。
    text: Vec<u8>,
    /// 停在一行中间。
    inside_line: bool,
}

impl Stray {
    /// 流里的错误，原样的 JSON；没有，或者没写完时为 None。
    pub fn error(&self) -> Option<String> {
        // 后面可能还跟着别的，例如 `data: [DONE]`，只看第一个值。
        let mut values = serde_json::Deserializer::from_slice(&self.text).into_iter::<Value>();
        let value = values.next()?.ok()?;
        (!value["error"].is_null()).then(|| value.to_string())
    }

    fn feed(&mut self, mut bytes: &[u8]) {
        if self.text.is_empty() {
            let starts = |byte: &u8| {
                let first = !self.inside_line;
                self.inside_line = !matches!(byte, b'\r' | b'\n');
                first && *byte == b'{'
            };
            let Some(start) = bytes.iter().position(starts) else {
                return;
            };
            bytes = &bytes[start..];
        }
        let room = LIMIT - self.text.len();
        self.text.extend(bytes.iter().take(room));
    }
}

/// 流里的事件。读完之后，没有按格式写的错误在 `stray` 里。
pub fn events<B: AsRef<[u8]>, E>(
    bytes: impl Stream<Item = Result<B, E>> + Unpin,
    stray: &mut Stray,
) -> impl Stream<Item = Result<Event, EventStreamError<E>>> + Unpin {
    bytes
        .inspect_ok(|bytes| stray.feed(bytes.as_ref()))
        .eventsource()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::stream;
    use std::convert::Infallible;

    /// 每次来 `size` 个字节，读出各个事件的内容，和没按格式写的错误。
    async fn read(text: &str, size: usize) -> (Vec<String>, Option<String>) {
        let chunks = text.as_bytes().chunks(size).map(Ok::<_, Infallible>);
        let mut stray = Stray::default();
        let events = events(stream::iter(chunks), &mut stray);
        let events: Vec<Event> = events.try_collect().await.unwrap();
        let data = events.into_iter().map(|event| event.data).collect();
        (data, stray.error())
    }

    #[tokio::test]
    async fn an_error_written_into_the_stream_is_kept() {
        let error = r#"{"error":{"message":"太长 {了}"}}"#;
        let pretty = "{\r\n  \"error\": {\n    \"message\": \"太长 {了}\"\n  }\n}\n";
        for (text, expected) in [
            (error.to_owned(), 0),
            (format!(": waiting\n\n: PING\n\n{error}"), 0),
            (format!(": waiting\r\n\r\n{pretty}"), 0),
            (format!("data: 一\n\n{error}\n\ndata: [DONE]\n\n"), 2),
        ] {
            for size in 1..=text.len() {
                let (data, found) = read(&text, size).await;
                assert_eq!((data.len(), found.as_deref()), (expected, Some(error)));
            }
        }
    }

    #[tokio::test]
    async fn what_is_not_an_error_is_left_alone() {
        for (text, expected) in [
            ("data: {\"error\":{}}\n\n", 1),
            (
                "event: a\ndata:{\"a\":1}\n\n: {\"error\":1}\n\ndata: 二\n\n",
                2,
            ),
            ("data: 一\n\n{\"error\":null,\"id\":1}\n", 1),
            ("data: 一\n\n{\"id\":1}\n{\"error\":{}}\n", 1),
            ("data: 一\n\n{\"error\":{\"mess", 1),
            ("data: 一\n\n", 1),
        ] {
            for size in 1..=text.len() {
                let (data, found) = read(text, size).await;
                assert_eq!((data.len(), found), (expected, None), "{text}");
            }
        }
    }

    #[tokio::test]
    async fn only_so_much_is_kept() {
        let long = format!("{{\"error\":\"{}\"}}", "长".repeat(LIMIT));
        assert_eq!(read(&long, 1000).await.1, None);
    }
}
