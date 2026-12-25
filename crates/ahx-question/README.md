# ahx-question

工具向用户提问的通道。宿主建一个 `Questions`，克隆出两份：一份给会提问的插件，用来提问并等待回答；一份给界面，用来取走问题、交回答案。

单独成一个 crate，是因为 `ahx-core` 用不到它，而插件和界面不该互相依赖。提问的有 [`ahx-ask`](../../plugins/ahx-ask/README.md) 和 [`ahx-strict`](../../plugins/ahx-strict/README.md)；对话框在 `ahx-cli` 的 `src/app/ask.rs`。

## 用法

```rust
use ahx_question::{Answer, Question, QuestionOption, Questions, Reply};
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

## 接口

| 名字 | 用途 |
| --- | --- |
| `Questions::ask` | 提出一组问题，等到有回答。没有时限；丢掉这个 future 就撤回 |
| `Questions::pending` | 最早提出、还没有回答的一组，和它的编号 |
| `Questions::answer` | 交回答案。已经撤回的返回 `false` |
| `Questions::waited` | 累计等了用户多久。算用时的时候要扣掉，例如目标 |
| `Reply` | 和问题一一对应，没答的是 `None`；`cancelled` 表示用户放弃了 |

## 要注意的

- 同时提出的几组排成一队，界面一次只看得到最早的一组。
- 没有人在另一头回答时，`ask` 会一直等下去。没有界面时不要提供会提问的工具；一定要问的，像 `ahx-strict` 那样自己加时限。
- 工具执行时要同时等 `ToolContext::cancellation_token`，中断才来得及，例子见 `plugins/ahx-ask/src/lib.rs`。
- 这里不检查问题写得对不对，也不写给模型看的话，那是插件的事。

全部内容在 `src/lib.rs`，测试在 `tests/questions.rs`。
