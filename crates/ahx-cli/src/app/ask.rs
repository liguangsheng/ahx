//! 回答工具的提问。一题一页，不止一题时最后加一页提交；操作方式照 Pi 的扩展
//! @juicesharp/rpiv-ask-user-question 2.16.0。

use super::{
    dialog::{cancels, moved},
    *,
};
use crate::{
    editor::Outcome,
    text::{Markdown, plain},
};
use ahx_host::view::question::{Answer, Question, QuestionOption, Reply};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// 正在打字时先不弹出，停下这么久才弹：免得手上的数字或回车被当成回答。
/// 用输入法选字时收不到按键，所以不能太短。
pub(super) const QUIET: Duration = Duration::from_secs(2);

pub(crate) struct AskDialog {
    id: u64,
    pub(crate) questions: Vec<Question>,
    /// 每题一页；最后多出的一页是提交页，只用到其中的备注。
    pub(crate) pages: Vec<Page>,
    /// 当前页，等于题数时是提交页。
    pub(crate) page: usize,
    /// 光标在第几行。题目页依次是各选项、自己写的一行，多选再加一行“下一题”；
    /// 提交页是“提交”和“取消”。
    pub(crate) row: usize,
    /// 当前这题自己写的回答，光标在那一行时接收按键。
    pub(crate) own: Editor,
    /// 打开着的备注。
    pub(crate) note: Option<Editor>,
    /// 收成一行，让出地方看对话。
    pub(crate) collapsed: bool,
}

#[derive(Default)]
pub(crate) struct Page {
    /// 已经定下的回答，不含备注。
    pub(crate) answer: Option<Answer>,
    /// 写了还没确认的回答；空串表示清空了原来的。
    draft: Option<String>,
    pub(crate) note: Option<String>,
    /// 各选项的预览，留着已经上过色的代码。
    pub(crate) previews: Vec<Markdown>,
}

/// 按键之后要做的事。
pub(super) enum Step {
    Stay,
    /// 用外部编辑器写回答。
    EditExternally,
    Done(Reply),
}

impl AskDialog {
    pub(crate) fn new(id: u64, questions: &[Question]) -> Self {
        let shown = |question: &Question| Question {
            header: plain(&question.header),
            text: plain(&question.text),
            options: question
                .options
                .iter()
                .map(|option| QuestionOption {
                    label: plain(&option.label),
                    description: plain(&option.description),
                    preview: option.preview.as_deref().map(plain),
                })
                .collect(),
            multiple: question.multiple,
        };
        let mut pages: Vec<Page> = questions
            .iter()
            .map(|question| Page {
                previews: question
                    .options
                    .iter()
                    .map(|_| Markdown::default())
                    .collect(),
                ..Page::default()
            })
            .collect();
        pages.push(Page::default());
        Self {
            id,
            questions: questions.iter().map(shown).collect(),
            pages,
            page: 0,
            row: 0,
            own: Editor::default(),
            note: None,
            collapsed: false,
        }
    }

    pub(crate) fn several(&self) -> bool {
        self.questions.len() > 1
    }

    /// 当前这题；提交页上没有。
    pub(crate) fn question(&self) -> Option<&Question> {
        self.questions.get(self.page)
    }

    /// 光标在自己写的那一行。
    pub(crate) fn writing(&self) -> bool {
        self.question()
            .is_some_and(|question| self.row == question.options.len())
    }

    /// 第 `page` 题自己写的内容，没确认的也算。
    pub(crate) fn written(&self, page: usize) -> String {
        let page = &self.pages[page];
        let confirmed = page.answer.as_ref().and_then(|answer| answer.text.clone());
        page.draft.clone().or(confirmed).unwrap_or_default()
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        // 没有 kitty 键盘协议的终端把 Ctrl-] 报成 Ctrl-5。
        if ctrl && matches!(key.code, KeyCode::Char(']' | '5')) {
            self.collapsed = !self.collapsed;
        } else if self.collapsed {
            if cancels(key) {
                return Step::Done(self.reply(true));
            }
        } else if let Some(note) = &mut self.note {
            if cancels(key) || note.handle(key) == Outcome::Submit {
                self.keep_note();
            }
        } else if let Some(page) = self.turned(key) {
            self.leave_row();
            self.open_page(page);
        } else if self.writing() {
            return self.own_key(key);
        } else if cancels(key) {
            return Step::Done(self.reply(true));
        } else if key.code == KeyCode::Char('n') && !ctrl {
            let mut editor = Editor::default();
            editor.set_text(self.pages[self.page].note.as_deref().unwrap_or_default());
            self.note = Some(editor);
        } else if let Some(row) = moved(self.row, self.rows(), key, 0) {
            self.go_to(row);
        } else if self.question().is_some() {
            return self.option_key(key);
        } else if key.code == KeyCode::Enter {
            return Step::Done(self.reply(self.row == 1));
        }
        Step::Stay
    }

    pub(super) fn paste(&mut self, text: &str) {
        if self.collapsed {
            return;
        }
        if let Some(note) = &mut self.note {
            note.paste(text);
        } else if self.writing() {
            self.own.paste(text);
        }
    }

    /// 切换题目的键要去的那一页；写字时左右键留给光标。
    fn turned(&self, key: KeyEvent) -> Option<usize> {
        let total = self.pages.len();
        let next = (self.page + 1) % total;
        let previous = (self.page + total - 1) % total;
        match key.code {
            _ if !self.several() => None,
            KeyCode::Tab => Some(next),
            KeyCode::BackTab => Some(previous),
            KeyCode::Right if !self.writing() => Some(next),
            KeyCode::Left if !self.writing() => Some(previous),
            _ => None,
        }
    }

    fn rows(&self) -> usize {
        self.question().map_or(2, |question| {
            question.options.len() + 1 + usize::from(question.multiple)
        })
    }

    /// 在选项或者“下一题”上按键。
    fn option_key(&mut self, key: KeyEvent) -> Step {
        let question = &self.questions[self.page];
        let (options, multiple) = (question.options.len(), question.multiple);
        match key.code {
            KeyCode::Char(' ') if multiple && self.row < options => self.toggle(self.row),
            KeyCode::Enter if multiple && self.row < options => self.toggle(self.row),
            KeyCode::Enter if multiple => return self.confirm_several(),
            KeyCode::Enter => return self.confirm(self.row),
            KeyCode::Char(digit @ '1'..='9') => match digit as usize - '1' as usize {
                row if row == options => self.go_to(row),
                row if row > options => {}
                row if multiple => self.toggle(row),
                row => return self.confirm(row),
            },
            _ => {}
        }
        Step::Stay
    }

    fn own_key(&mut self, key: KeyEvent) -> Step {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let line = self.own.before_cursor().0;
        let last = self.own.text().matches('\n').count();
        match key.code {
            _ if cancels(key) => return Step::Done(self.reply(true)),
            KeyCode::Char('g') if ctrl => return Step::EditExternally,
            // 不管光标在哪都整个清空。
            KeyCode::Char('u') if ctrl => self.own.set_text(""),
            KeyCode::Up if line == 0 => self.go_to((self.row + self.rows() - 1) % self.rows()),
            KeyCode::Down if line == last => self.go_to((self.row + 1) % self.rows()),
            _ => {
                if self.own.handle(key) == Outcome::Submit {
                    return self.confirm_own();
                }
            }
        }
        Step::Stay
    }

    fn go_to(&mut self, row: usize) {
        if row == self.row {
            return;
        }
        self.leave_row();
        self.row = row;
        if self.writing() {
            self.load_own();
        }
    }

    /// 离开自己写的那一行时留下写了一半的内容；多选里写了就算选上。
    fn leave_row(&mut self) {
        if self.writing() {
            self.pages[self.page].draft = Some(self.own.expanded());
            if self.questions[self.page].multiple {
                self.choose(self.chosen());
            }
        }
    }

    fn load_own(&mut self) {
        let text = self.written(self.page);
        self.own = Editor::default();
        self.own.set_text(&text);
    }

    /// 翻到一页，光标放在选定的那一项上，随手按下 Enter 不会改掉它。自己写的回答例外，
    /// 光标放在第一行：停在写字的那一行，左右键就不能翻页了。
    fn open_page(&mut self, page: usize) {
        self.page = page;
        self.row = match (self.question(), &self.pages[page].answer) {
            (Some(question), Some(_)) if question.multiple => question.options.len() + 1,
            (Some(_), Some(answer)) => answer.chosen.first().copied().unwrap_or(0),
            _ => 0,
        };
        self.load_own();
    }

    fn chosen(&self) -> Vec<usize> {
        let answer = self.pages[self.page].answer.as_ref();
        answer
            .map(|answer| answer.chosen.clone())
            .unwrap_or_default()
    }

    fn toggle(&mut self, option: usize) {
        let mut chosen = self.chosen();
        match chosen.binary_search(&option) {
            Ok(at) => {
                chosen.remove(at);
            }
            Err(at) => chosen.insert(at, option),
        }
        self.choose(chosen);
    }

    /// 记下多选题的勾选，什么都没选也没写时算没答。
    fn choose(&mut self, chosen: Vec<usize>) {
        let text = Some(self.written(self.page)).filter(|text| !text.trim().is_empty());
        let answered = !chosen.is_empty() || text.is_some();
        self.pages[self.page].answer = answered.then_some(Answer {
            chosen,
            text,
            note: None,
        });
    }

    fn confirm(&mut self, option: usize) -> Step {
        self.settle(Answer {
            chosen: vec![option],
            ..Answer::default()
        })
    }

    /// 确认自己写的回答。空白不算回答，停在这一行；想跳过这题就直接翻页。
    fn confirm_own(&mut self) -> Step {
        if self.questions[self.page].multiple {
            return self.confirm_several();
        }
        let text = self.own.expanded();
        if text.trim().is_empty() {
            return Step::Stay;
        }
        self.pages[self.page].draft = None;
        self.settle(Answer {
            text: Some(text),
            ..Answer::default()
        })
    }

    /// 确认多选题；一项都没选也算答过。
    fn confirm_several(&mut self) -> Step {
        let text = Some(self.own.expanded()).filter(|text| !text.trim().is_empty());
        let chosen = self.chosen();
        self.pages[self.page].draft = None;
        self.settle(Answer {
            chosen,
            text,
            note: None,
        })
    }

    /// 定下当前这题；只有一题时就此交卷，否则翻到下一页。
    fn settle(&mut self, answer: Answer) -> Step {
        self.pages[self.page].answer = Some(answer);
        if !self.several() {
            return Step::Done(self.reply(false));
        }
        self.open_page(self.page + 1);
        Step::Stay
    }

    fn keep_note(&mut self) {
        if let Some(editor) = self.note.take() {
            let text = editor.expanded().trim().to_owned();
            self.pages[self.page].note = Some(text).filter(|text| !text.is_empty());
        }
    }

    fn reply(&self, cancelled: bool) -> Reply {
        let (pages, submit) = self.pages.split_at(self.questions.len());
        let answered = |page: &Page| {
            let answer = page.answer.clone()?;
            Some(Answer {
                note: page.note.clone(),
                ..answer
            })
        };
        Reply {
            answers: pages.iter().map(answered).collect(),
            note: submit[0].note.clone(),
            cancelled,
        }
    }
}

impl App {
    /// 有新的提问就弹出对话框，问题撤回了就关掉。返回是否需要重画。
    pub(crate) fn poll_questions(&mut self) -> bool {
        let pending = self.questions.pending();
        if let Some(Dialog::Ask(open)) = &self.main.dialog {
            let withdrawn = pending.is_none_or(|(id, _)| id != open.id);
            if withdrawn {
                self.main.dialog = None;
            }
            return withdrawn;
        }
        let Some((id, questions)) = pending else {
            return false;
        };
        // 在子代理里打字不要紧：回到主会话才看得到它。
        let typing = self.visit.is_none() && self.last_typed.is_some_and(|at| at.elapsed() < QUIET);
        if self.main.dialog.is_some() || typing {
            return false;
        }
        self.open(Dialog::Ask(Box::new(AskDialog::new(id, &questions))));
        self.bell = true;
        true
    }

    pub(super) fn ask_key(&mut self, key: KeyEvent) {
        if self.scroll_key(key) {
            return;
        }
        let Some(Dialog::Ask(ask)) = &mut self.main.dialog else {
            return;
        };
        match ask.key(key) {
            Step::Stay => {}
            Step::EditExternally => self.edit_externally(),
            Step::Done(reply) => {
                self.questions.answer(ask.id, reply);
                self.main.dialog = None;
            }
        }
    }
}
