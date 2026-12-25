# ahx-view

插件给界面的内容：一次工具调用在对话流里怎么显示，以及状态栏的标签和输入框上方的面板。

插件只说写什么、每段文字起什么作用；折行、对齐和颜色由界面定。这样界面不用认识具体的插件，插件也不用依赖终端库。只有数据类型，不依赖别的 ahx crate。

## 工具调用怎么显示

```rust
use ahx_view::{Call, Lead, Part, Record, Role, Row, Stage, ToolView};
use serde_json::json;

/// 平时一行 `Weather  上海`，展开后下面接着工具的输出。
fn weather(call: &Call<'_>) -> Option<Record> {
    let city = call.arguments["city"].as_str().unwrap_or_default();
    let name = Part::new(Role::Title, "Weather");
    let title = [name, Part::new(Role::Muted, city)];
    let mut rows = vec![Row::clipped(Lead::None, title)];
    if let Some(output) = call.output.filter(|_| call.expanded) {
        let text = Part::new(Role::Output, output.text);
        rows.push(Row::wrapped(Lead::Under, [text]));
    }
    Some(Record::new(Stage::Step, rows))
}

let view: ToolView = weather;
let arguments = json!({"city": "上海"});
let record = view(&Call {
    arguments: &arguments,
    output: None,
    failed: false,
    expanded: false,
});
assert_eq!(record.unwrap().rows.len(), 1);
```

宿主在 [`ahx-host`](../ahx-host/README.md) 的 `tool_view` 里按工具名登记。没有登记的，界面照通用的写法列出名字、参数和输出；返回 `None` 的不显示。

`Record::stage` 决定这条记录做完之后怎么样：

| `Stage` | 做完之后 |
| --- | --- |
| `Step` | 和前后的步骤并成一行 |
| `Command` | 同上，算执行了一条命令 |
| `Named { verb, unit }` | 同上，并成一行时写 `fetched docs.rs/serde` 或 `fetched 3 pages` |
| `Lasting` | 一直显示，例如派出去的子代理 |
| `Waiting`、`Answered` | 在等用户，和用户的答复；一直显示 |
| `Remark { mark, role }` | 对前面这些事的旁注，单独成段，左边画自己的记号 |

## 一直显示的内容

插件提供一个返回 `PluginView` 的方法，宿主把它包成 `LiveView` 交给界面。界面每次刷新都会同步调用，所以里面只应读写内存。

```rust
use ahx_view::{LiveView, Part, PluginView, Role};
use std::sync::{Arc, Mutex};

// 插件和界面看的是同一份状态。
let running = Arc::new(Mutex::new(2));
let state = Arc::clone(&running);
let view: LiveView = Arc::new(move || PluginView {
    status: Some(format!("后台 {}", state.lock().unwrap())),
    panel: vec![Part::new(Role::Muted, "cargo test")],
});

*running.lock().unwrap() = 1;
assert_eq!(view().status.as_deref(), Some("后台 1"));
```

## 例子

| 想要 | 看 |
| --- | --- |
| 最短的一份 | `plugins/ahx-todo/src/record.rs` |
| 标题后面带结果，例如 `1.1 MB` | `plugins/ahx-web/src/record.rs` |
| 点一行进到子代理或者后台命令里（`Row::inside`） | `plugins/ahx-agent/src/record.rs`、`plugins/ahx-background/src/record.rs` |
| 面板 | `plugins/ahx-todo/src/view.rs` |

全部内容在 `src/lib.rs`。怎么画在 `ahx-cli` 的 `src/transcript/tool/` 和 `src/ui.rs`，测试也在那边。
