# ahx-view

插件和界面之间的接口：给用户看什么，问用户什么。两边只认识这里的类型，不用互相依赖，由宿主接上；它自己也不依赖别的 ahx crate。

给用户看的，插件只说写什么、每段文字起什么作用；折行、对齐和颜色由界面定。这样界面不用认识具体的插件，插件也不用依赖终端库。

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

## 向用户提问

宿主建一个 `Questions`，克隆出两份：一份给会提问的插件，用来提问并等待回答；一份给界面，用来取走问题、交回答案。

```rust
use ahx_view::question::{Answer, Question, QuestionOption, Questions, Reply};
use std::time::Duration;

#[tokio::main]
async fn main() {
    let questions = Questions::default();

    // 界面这一头：不时看看有没有问题，有就让用户答。
    let interface = questions.clone();
    tokio::spawn(async move {
        let (id, asked) = loop {
            match interface.pending() {
                Some(pending) => break pending,
                None => tokio::time::sleep(Duration::from_millis(1)).await,
            }
        };
        assert_eq!(asked[0].text, "用哪种缓存策略？");
        let second = Answer {
            chosen: vec![1],
            ..Answer::default()
        };
        interface.answer(
            id,
            Reply {
                answers: vec![Some(second)],
                ..Reply::default()
            },
        );
    });

    // 工具这一头：一直等到有回答。
    let option = |label: &str| QuestionOption {
        label: label.into(),
        ..QuestionOption::default()
    };
    let question = Question {
        text: "用哪种缓存策略？".into(),
        options: vec![option("LRU"), option("TTL")],
        ..Question::default()
    };
    let reply = questions.ask(vec![question]).await;
    assert_eq!(reply.answers[0].as_ref().unwrap().chosen, [1]);
}
```

| 名字 | 用途 |
| --- | --- |
| `Questions::ask` | 提出一组问题，等到有回答。没有时限；丢掉这个 future 就撤回 |
| `Questions::pending` | 最早提出、还没有回答的一组，和它的编号 |
| `Questions::answer` | 交回答案。已经撤回的返回 `false` |
| `Questions::waited` | 累计等了用户多久。算用时的时候要扣掉，例如目标 |
| `Reply` | 和问题一一对应，没答的是 `None`；`cancelled` 表示用户放弃了 |

- 同时提出的几组排成一队，界面一次只看得到最早的一组。
- 没有人在另一头回答时，`ask` 会一直等下去。没有界面时不要提供会提问的工具；一定要问的，自己加时限。
- 工具执行时要同时等 `ToolContext::cancellation_token`，中断才来得及，例子见 `plugins/ahx-ask/src/lib.rs`。
- 通道不检查问题写得对不对，也不写给模型看的话，那是插件的事。

## 例子

| 想要 | 看 |
| --- | --- |
| 最短的一份 | `plugins/ahx-todo/src/record.rs` |
| 标题后面带结果，例如 `1.1 MB` | `plugins/ahx-web/src/record.rs` |
| 点一行进到子代理或者后台命令里（`Row::inside`） | `plugins/ahx-agent/src/record.rs`、`plugins/ahx-background/src/record.rs` |
| 面板 | `plugins/ahx-todo/src/view.rs` |
| 提问，中断时停止等待 | `plugins/ahx-ask/src/lib.rs` |

提问在 `src/question.rs`，测试在 `tests/questions.rs`；其余都在 `src/lib.rs`。怎么画在 `ahx-cli` 的 `src/transcript/tool/` 和 `src/ui.rs`，提问的对话框在 `src/app/ask.rs` 和 `src/ui/ask.rs`，测试也在那边。
