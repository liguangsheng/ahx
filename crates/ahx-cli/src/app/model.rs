use super::*;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

// PageUp/PageDown 一次移动的行数，与选择器可见行数一致。
const PICKER_PAGE: usize = 10;

const NO_MODELS: &str = "没有可选模型：在 settings.json 的 models 中配置";

impl App {
    fn available_thinking_levels(&self) -> Option<Vec<ThinkingLevel>> {
        self.agent
            .try_lock()
            .ok()
            .map(|agent| agent.thinking_settings().supported_levels())
    }

    pub(crate) fn toggle_thinking(&mut self) {
        self.show_thinking = !self.show_thinking;
        for line in &mut self.lines {
            if line.kind == LineKind::Thinking {
                line.rendered = None;
            }
        }
        self.scroll.offset = None;
    }

    pub(crate) fn set_thinking_level(&mut self, requested: ThinkingLevel) {
        let Some(levels) = self.available_thinking_levels() else {
            self.notify("请求进行中");
            return;
        };
        if levels.is_empty() || (levels.len() == 1 && levels[0] == ThinkingLevel::Off) {
            self.notify("当前模型不支持 thinking");
            return;
        }
        let effective = requested.clamp(&levels);
        self.thinking_level = effective;
        if effective != requested {
            self.notify(format!("模型不支持 {requested}，已切换到 {effective}"));
        } else {
            self.notify(format!("Thinking：{effective}"));
        }
    }

    pub(crate) fn thinking_command(&mut self, argument: &str) {
        let Some(levels) = self.available_thinking_levels() else {
            self.notify("请求进行中");
            return;
        };
        if levels.is_empty() || (levels.len() == 1 && levels[0] == ThinkingLevel::Off) {
            self.notify("当前模型不支持 thinking");
            return;
        }
        if argument.is_empty() {
            let selected = levels
                .iter()
                .position(|level| *level == self.thinking_level)
                .unwrap_or(0);
            self.thinking_picker = Some(ThinkingPicker { levels, selected });
            return;
        }
        match argument.parse::<ThinkingLevel>() {
            Ok(level) => self.set_thinking_level(level),
            Err(error) => self.notify(error),
        }
    }

    pub(crate) fn cycle_thinking(&mut self) {
        let Some(levels) = self.available_thinking_levels() else {
            self.notify("请求进行中");
            return;
        };
        if levels.len() <= 1 {
            self.notify("当前模型不支持 thinking");
            return;
        }
        let current = levels
            .iter()
            .position(|level| *level == self.thinking_level)
            .unwrap_or(0);
        self.set_thinking_level(levels[(current + 1) % levels.len()]);
    }

    pub(super) fn thinking_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = &mut self.thinking_picker else {
            return;
        };
        match key.code {
            KeyCode::Esc => self.thinking_picker = None,
            KeyCode::Up => {
                picker.selected = picker.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                picker.selected = (picker.selected + 1).min(picker.levels.len().saturating_sub(1));
            }
            KeyCode::Enter => {
                let level = picker.levels[picker.selected];
                self.thinking_picker = None;
                self.set_thinking_level(level);
            }
            _ => {}
        }
    }

    pub(super) async fn model_command(&mut self, term: &str) {
        if self.catalog.entries().is_empty() {
            self.notify(NO_MODELS);
            return;
        }
        if let Some(index) = self.catalog.exact(term) {
            self.switch_model(index).await;
        } else {
            self.open_picker(term);
        }
    }

    /// Ctrl-P / Shift-Ctrl-P：切到下一个 / 上一个可用模型，同 Pi。
    pub(super) async fn cycle_model(&mut self, forward: bool) {
        if let Some(index) = self.catalog.cycle(self.current_model, forward) {
            self.switch_model(index).await;
        } else if self.catalog.entries().is_empty() {
            self.notify(NO_MODELS);
        } else if self.current_model.is_some() {
            self.notify("只有一个可用模型");
        } else {
            self.notify("没有可用模型：目录里的协议都还不支持");
        }
    }

    fn open_picker(&mut self, query: &str) {
        self.completion = None;
        let mut picker = Picker {
            query: query.to_owned(),
            matches: Vec::new(),
            selected: 0,
        };
        self.refilter(&mut picker);
        self.picker = Some(picker);
    }

    // 有查询时停在最佳匹配；清空查询后保持原位置，同 Pi。刚打开时第一行是当前模型。
    fn refilter(&self, picker: &mut Picker) {
        picker.matches = self.catalog.filter(&picker.query, self.current_model);
        picker.selected = if picker.query.trim().is_empty() {
            picker.selected.min(picker.matches.len().saturating_sub(1))
        } else {
            0
        };
    }

    pub(super) fn picker_append(&mut self, text: &str) {
        let Some(mut picker) = self.picker.take() else {
            return;
        };
        picker
            .query
            .extend(text.chars().filter(|c| !c.is_control()));
        self.refilter(&mut picker);
        self.picker = Some(picker);
    }

    /// 翻页和滚轮：停在两端。
    pub(super) fn picker_move(&mut self, delta: isize) {
        if let Some(picker) = &mut self.picker {
            let last = picker.matches.len().saturating_sub(1);
            picker.selected = picker.selected.saturating_add_signed(delta).min(last);
        }
    }

    /// 方向键：到头后回到另一端，同 Pi。
    fn picker_cycle(&mut self, delta: isize) {
        if let Some(picker) = &mut self.picker
            && !picker.matches.is_empty()
        {
            let len = picker.matches.len() as isize;
            picker.selected = (picker.selected as isize + delta).rem_euclid(len) as usize;
        }
    }

    pub(super) async fn picker_key(&mut self, key: KeyEvent) {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let typed = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let page = PICKER_PAGE as isize;
        match key.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Enter => {
                let choice = self
                    .picker
                    .as_ref()
                    .and_then(|picker| picker.matches.get(picker.selected).copied());
                // 切换失败（例如协议不支持）时保持打开，方便另选。
                if let Some(index) = choice
                    && self.switch_model(index).await
                {
                    self.picker = None;
                }
            }
            KeyCode::Up => self.picker_cycle(-1),
            KeyCode::Down => self.picker_cycle(1),
            KeyCode::Char('p') if ctrl => self.picker_cycle(-1),
            KeyCode::Char('n') if ctrl => self.picker_cycle(1),
            KeyCode::PageUp => self.picker_move(-page),
            KeyCode::PageDown => self.picker_move(page),
            KeyCode::Char('u') if ctrl => {
                if let Some(mut picker) = self.picker.take() {
                    picker.query.clear();
                    self.refilter(&mut picker);
                    self.picker = Some(picker);
                }
            }
            KeyCode::Backspace => {
                if let Some(mut picker) = self.picker.take() {
                    picker.query.pop();
                    self.refilter(&mut picker);
                    self.picker = Some(picker);
                }
            }
            KeyCode::Char(c) if typed => self.picker_append(&c.to_string()),
            _ => {}
        }
    }

    /// 返回是否已切换。请求进行中不切换：新模型只在两轮之间接手。
    pub(super) async fn switch_model(&mut self, index: usize) -> bool {
        if self.busy || self.bash_running() || self.session_picker.is_some() {
            self.notify("请求进行中");
            return false;
        }
        let entry = &self.catalog.entries()[index];
        let (target, provider) = (entry.name.clone(), entry.provider.clone());
        let switch = match self.catalog.connect(index) {
            Ok(switch) => switch,
            Err(error) => {
                // {:#} 带上完整原因链，否则只剩“初始化模型 … 失败”。
                self.notify(format!("无法切换到 {target}：{error:#}"));
                return false;
            }
        };
        let previous_thinking = self.thinking_level;
        let effective_thinking = previous_thinking.clamp(&switch.thinking.supported_levels());
        let model_id = self.catalog.entries()[index].model.clone();
        let context_window = {
            let mut agent = self.agent.lock().await;
            agent.set_model(switch.model, switch.temperature, switch.max_tool_rounds);
            agent.record_model_change(&provider, &model_id);
            agent.context_usage().context_window
        };
        self.context_usage.context_window = context_window;
        self.thinking_level = effective_thinking;
        self.model = switch.name.clone();
        self.current_model = Some(index);
        // 两次切换之间没有新消息时只更新同一张卡片：连按 Ctrl-P 不刷屏。
        let text = format!("{} · {provider}", switch.name);
        match self.lines.last_mut() {
            Some(line) if line.kind == LineKind::System && line.label == "MODEL" => {
                line.text = text;
                line.arrived = self.motion.now;
                line.rendered = None;
            }
            _ => {
                self.push(LineKind::System, "MODEL", text);
            }
        }
        self.scroll.offset = None;
        // 切换本身由顶栏和卡片体现；只有缺少密钥这种看不出来的问题才提示。
        if let Some(name) = switch.missing_key {
            self.notify(format!("未设置环境变量 {name}"));
        } else if effective_thinking != previous_thinking {
            self.notify(format!(
                "模型不支持 {previous_thinking}，已切换到 {effective_thinking}"
            ));
        }
        // 菜单里的 ✓ 跟着当前模型走。
        if self.completion.is_some() {
            self.refresh_completion();
        }
        true
    }
}
