# ahx-sse

读服务端用 SSE 发来的回复，三个适配器共用。解析交给 `eventsource-stream`，这里多做一件事：认出没有按 SSE 格式写的错误。

有的网关先用注释行占住连接，这时状态码已经是 200；之后才出错，就把 JSON 直接写在后面，没有 `data:`：

```text
: waiting for the upstream

{"error":{"message":"prompt is too long"}}
```

按规范解析会丢掉这一行，看上去只是流断了，超长和拒绝回答都认不出来。

## 用法

```rust
use ahx_sse::{Event, Stray, events};
use futures::{TryStreamExt, stream};
use std::convert::Infallible;

#[tokio::main]
async fn main() {
    // 平常是 reqwest 的 bytes_stream()。
    let body = "data: one\n\n{\"error\":{\"message\":\"prompt is too long\"}}\n";
    let bytes = stream::iter([Ok::<_, Infallible>(body)]);

    let mut stray = Stray::default();
    let seen: Vec<Event> = events(bytes, &mut stray).try_collect().await.unwrap();
    assert_eq!(seen[0].data, "one");

    // 流读完了，对方却没有说完：看看有没有留下错误。
    assert_eq!(
        stray.error().as_deref(),
        Some(r#"{"error":{"message":"prompt is too long"}}"#)
    );
}
```

## 接口

| 名字 | 用途 |
| --- | --- |
| `events` | 把字节流变成事件流，同时把没按格式写的内容留给 `Stray` |
| `Stray::error` | 留下的内容是带 `error` 的 JSON 时原样返回；没有，或者没写完时为 `None` |
| `Event`、`EventStreamError` | 从 `eventsource-stream` 转出来的，适配器不用自己依赖它 |

- `Stray` 从第一个在行首的 `{` 开始留，最多 64 KB。
- 按格式写在 `data:` 里的错误不归它管，由适配器读事件时处理。
- 读到错误之后该不该重发，由适配器交给 `ahx-core` 的 `ModelError` 判断，这里不管。

全部内容和测试在 `src/lib.rs`。测试把同一段文字切成各种大小喂进去，一个字节一个字节来也要读得一样。
