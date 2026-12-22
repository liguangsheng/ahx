//! 提醒的节奏，照 @pi9/todo 的 `reminder-cadence.ts`。
//! 例如模型连续 8 次请求没碰过 todo，或 4 次以上且输出已满 16000 token，就提醒一次。

const MIN_TURNS: usize = 4;
const MAX_TURNS: usize = 8;
const OUTPUT_TOKENS: u64 = 16_000;
/// 扩展默认是 2。
const MAX_PER_RUN: usize = 5;

#[derive(Default)]
pub(crate) struct Cadence {
    /// 上次更新计划或提醒之后，完成了几次请求、输出了多少 token。
    turns: usize,
    output_tokens: u64,
    sent_this_run: usize,
    /// 已经请求过模型：下一个边界要结算上一次请求。
    requested: bool,
    /// 上一次请求的回复用过 todo。
    touched: bool,
}

impl Cadence {
    pub(crate) fn touch(&mut self) {
        self.touched = true;
    }

    /// 即将请求模型：结算上一次请求；新的一轮重新计提醒次数。
    pub(crate) fn begin_request(&mut self, round: usize, output_tokens: u64) {
        if std::mem::take(&mut self.touched) {
            self.restart();
        } else if self.requested {
            self.turns += 1;
            self.output_tokens += output_tokens;
        }
        self.requested = true;
        if round == 1 {
            self.sent_this_run = 0;
        }
    }

    /// 模型刚看过完整的计划，重新计数。
    pub(crate) fn restart(&mut self) {
        self.turns = 0;
        self.output_tokens = 0;
    }

    /// 到了该提醒的时候就记一次并返回 true。
    pub(crate) fn take_due(&mut self) -> bool {
        let stale = self.turns >= MAX_TURNS || self.output_tokens >= OUTPUT_TOKENS;
        if self.turns < MIN_TURNS || !stale || self.sent_this_run >= MAX_PER_RUN {
            return false;
        }
        self.restart();
        self.sent_this_run += 1;
        true
    }
}
