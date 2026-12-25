//! 切换模型和 thinking 档位。

use super::{
    dialog::{PAGE, cancels, moved},
    *,
};
use crate::editor::Outcome;
use crossterm::event::{KeyCode, KeyEvent};

const NO_MODELS: &str = "没有可选模型：在 settings.json 的 providers 中配置";

impl App {
    pub(crate) fn toggle_thinking(&mut self) {
        self.hide_thinking = !self.hide_thinking;
        self.show_flash(if self.hide_thinking {
            "Thinking blocks: hidden"
        } else {
            "Thinking blocks: visible"
        });
    }

    /// 忙时也能改，下一轮开始生效。
    pub(crate) fn set_thinking_level(&mut self, requested: ThinkingLevel) {
        if !self.can_think() {
            return;
        }
        self.main.thinking_level = requested.clamp(&self.thinking_levels);
        let level = self.main.thinking_level;
        self.main
            .transcript
            .status(format!("Thinking level: {level}"));
        // 空闲时改的，下一轮开始时再交给 Agent。
        if self.main.busy {
            self.agent_queue.choose_thinking_level(level);
            tokio::spawn(self.settle_choices());
        }
    }

    /// 让 Agent 换上选好的。请求进行中拿不到它，排在这一轮后面；目标接着跑时，它自己先换。
    fn settle_choices(&self) -> impl Future<Output = ()> + use<> {
        let (agent, events) = (Arc::clone(&self.agent), self.event_tx.clone());
        async move {
            let mut agent = agent.lock().await;
            agent.settle_choices(|event| {
                let _ = events.send(event);
            });
        }
    }

    fn can_think(&mut self) -> bool {
        let can = self
            .thinking_levels
            .iter()
            .any(|level| *level != ThinkingLevel::Off);
        if !can {
            self.main
                .transcript
                .status("Current model does not support thinking");
        }
        can
    }

    pub(crate) fn thinking_command(&mut self, argument: &str) {
        if !argument.is_empty() {
            match argument.parse::<ThinkingLevel>() {
                Ok(level) => self.set_thinking_level(level),
                Err(error) => self.main.transcript.push(Item::error(error)),
            }
            return;
        }
        if self.can_think() {
            self.open(Dialog::Thinking(ThinkingPicker {
                levels: self.thinking_levels.clone(),
                selected: self.thinking_position(),
            }));
        }
    }

    fn thinking_position(&self) -> usize {
        self.thinking_levels
            .iter()
            .position(|level| *level == self.main.thinking_level)
            .unwrap_or(0)
    }

    pub(crate) fn cycle_thinking(&mut self) {
        if self.can_think() {
            let next = (self.thinking_position() + 1) % self.thinking_levels.len();
            self.set_thinking_level(self.thinking_levels[next]);
        }
    }

    pub(super) async fn model_command(&mut self, term: &str) {
        if self.catalog.entries().is_empty() {
            self.main.transcript.status(NO_MODELS);
        } else if let Some(index) = self.catalog.exact(term) {
            self.switch_model(index).await;
        } else {
            let mut search = Editor::default();
            search.set_text(term);
            self.open(Dialog::Model(ModelPicker {
                search,
                matches: Vec::new(),
                selected: 0,
            }));
            self.filter_models();
        }
    }

    /// Ctrl-P / Shift-Ctrl-P：切到下一个 / 上一个可用模型。
    pub(super) async fn cycle_model(&mut self, forward: bool) {
        if let Some(index) = self.catalog.cycle(self.current_model, forward) {
            self.switch_model(index).await;
        } else if self.catalog.entries().is_empty() {
            self.main.transcript.status(NO_MODELS);
        } else {
            self.main.transcript.status("Only one model available");
        }
    }

    /// 有查询时停在最佳匹配；清空查询后保持原位置。刚打开时第一行是当前模型。
    pub(super) fn filter_models(&mut self) {
        let Some(Dialog::Model(picker)) = &mut self.main.dialog else {
            return;
        };
        let query = picker.search.text();
        picker.matches = self.catalog.filter(&query, self.current_model);
        picker.selected = if query.trim().is_empty() {
            picker.selected.min(picker.matches.len().saturating_sub(1))
        } else {
            0
        };
    }

    pub(super) async fn model_picker_key(&mut self, key: KeyEvent) {
        let Some(Dialog::Model(picker)) = &mut self.main.dialog else {
            return;
        };
        if cancels(key) {
            self.main.dialog = None;
        } else if key.code == KeyCode::Enter {
            // 切换失败（例如协议不支持）时保持打开，方便另选。
            if let Some(index) = picker.matches.get(picker.selected).copied()
                && self.switch_model(index).await
            {
                self.main.dialog = None;
            }
        } else if let Some(selected) = moved(picker.selected, picker.matches.len(), key, PAGE) {
            picker.selected = selected;
        } else if picker.search.handle(key) == Outcome::Changed {
            self.filter_models();
        }
    }

    /// 返回是否选中了。请求进行中也能选：这一轮照旧，下一轮开始换上。
    pub(super) async fn switch_model(&mut self, index: usize) -> bool {
        let entry = &self.catalog.entries()[index];
        let target = entry.name.clone();
        let switch = match self.catalog.connect(index) {
            Ok(switch) => switch,
            Err(error) => {
                // {:#} 带上完整原因链，否则只剩“初始化模型 … 失败”。
                self.main
                    .transcript
                    .push(Item::error(format!("无法切换到 {target}：{error:#}")));
                return false;
            }
        };
        self.thinking_levels = switch.thinking.supported_levels();
        self.main.thinking_level = self.main.thinking_level.clamp(&self.thinking_levels);
        self.main.model = switch.name.clone();
        self.current_model = Some(index);
        let level = self.main.thinking_level;
        let mut said = format!("Switched to {}", switch.name);
        if level != ThinkingLevel::Off {
            said.push_str(&format!(" (thinking: {level})"));
        }
        let missing_key = switch.missing_key.clone();
        self.agent_queue.choose_model(entry.choose(switch));
        self.agent_queue.choose_thinking_level(level);
        if self.main.busy {
            said.push_str(" from the next turn");
            tokio::spawn(self.settle_choices());
        } else {
            self.settle_choices().await;
            self.drain_events();
        }
        self.main.transcript.status(said);
        if let Some(name) = missing_key {
            self.main
                .transcript
                .push(Item::warning(format!("未设置环境变量 {name}")));
        }
        self.remember_model(index);
        if self.completion.is_some() {
            self.refresh_completion();
        }
        true
    }

    /// 写不进去时提示一次，之后不再尝试，免得每次切换都报。
    fn remember_model(&mut self, index: usize) {
        let Some(last_model) = &self.last_model else {
            return;
        };
        if let Err(error) = last_model.save(&self.catalog.entries()[index]) {
            self.last_model = None;
            self.main.transcript.push(Item::warning(format!(
                "没能记住模型，下次启动不会沿用：{error:#}"
            )));
        }
    }
}
