//! 题目页的正文：各选项、自己写的一行，多选再加“下一题”。

use super::*;

impl Painter<'_> {
    /// 第 `page` 题的正文。`room` 是最多能占的行数，只有带预览的题会按它收缩。
    pub(super) fn body(&self, page: usize, room: Option<usize>) -> Body {
        if self.ask.questions[page].multiple {
            self.several_choices(page)
        } else if self.shows_preview(page) {
            self.beside_preview(page, room)
        } else {
            self.single_choice(page, self.width)
        }
    }

    /// 光标移来移去，这一题最高时有多少行。
    pub(super) fn tallest(&self, page: usize, room: Option<usize>) -> usize {
        let now = self.body(page, room).lines.len();
        if self.shows_preview(page) {
            now.max(self.tallest_preview(page, room))
        } else {
            now
        }
    }

    /// 自己写回答时预览没有用处，让出整个宽度。
    fn shows_preview(&self, page: usize) -> bool {
        let writing = page == self.ask.page && self.ask.writing();
        self.previews.any(page) && !writing
    }

    fn active(&self, page: usize, row: usize) -> bool {
        page == self.ask.page && self.ask.note.is_none() && self.ask.row == row
    }

    /// 单选：光标所在和已经选定的一行用强调色，选定的加 ✔。
    pub(super) fn single_choice(&self, page: usize, width: usize) -> Body {
        let question = &self.ask.questions[page];
        let answer = self.ask.pages[page].answer.as_ref();
        let chosen = answer.and_then(|answer| answer.chosen.first());
        let own = question.options.len();
        let number = digits(own + 1);
        let indent = POINTER_WIDTH + number + 2;
        let room = width.saturating_sub(indent).max(1);
        let marked = self.theme.bold(Token::Accent);
        let muted = self.theme.fg(Token::Muted);

        let mut body = Body::default();
        for row in 0..=own {
            let active = self.active(page, row);
            let option = question.options.get(row);
            let (label, confirmed) = match option {
                Some(option) if chosen == Some(&row) => (format!("{} ✔", option.label), true),
                Some(option) => (option.label.clone(), false),
                None => self.own_label(page),
            };
            let style = if active || confirmed {
                marked
            } else {
                Style::new()
            };
            let rows = if active && row == own {
                self.input_rows(style, room)
            } else {
                wrap_spans(&[Span::styled(label, style)], room)
            };
            let pointer = if active { POINTER } else { NO_POINTER };
            let prefix = format!("{pointer}{:>number$}. ", row + 1);
            let start = body.lines.len();
            body.hang(vec![Span::styled(prefix, style)], rows);
            if let Some(option) = option {
                let description = Span::styled(option.description.clone(), muted);
                body.indent(indent, wrap_words(description, room));
            }
            if active {
                body.focus = Some(start..body.lines.len());
            }
        }
        body
    }

    /// 多选：每项前面一个勾选框，说明只缩进两列。
    fn several_choices(&self, page: usize) -> Body {
        let question = &self.ask.questions[page];
        let answer = self.ask.pages[page].answer.as_ref();
        let own = question.options.len();
        let number = digits(own + 1);
        let room = self.width.saturating_sub(own_prefix(question)).max(1);
        let accent = self.theme.fg(Token::Accent);
        let muted = self.theme.fg(Token::Muted);
        let lead = |active: bool, row: usize, checked: bool, base: Style| {
            let pointer = if active { POINTER } else { NO_POINTER };
            vec![
                Span::styled(pointer, accent.patch(base)),
                Span::styled(format!("{:>number$}. ", row + 1), base),
                if checked {
                    Span::styled("[✔]", accent.patch(base))
                } else {
                    Span::styled("[ ]", muted.patch(base))
                },
                Span::styled(" ", base),
            ]
        };

        let mut body = Body::default();
        for (row, option) in question.options.iter().enumerate() {
            let active = self.active(page, row);
            let checked = answer.is_some_and(|answer| answer.chosen.contains(&row));
            let style = if active {
                self.theme.bold(Token::Accent)
            } else {
                Style::new()
            };
            let label = Line::from(Span::styled(option.label.replace('\n', " "), style));
            let mut line = lead(active, row, checked, Style::new());
            line.extend(truncate(&label, room, "…").spans);
            let start = body.lines.len();
            body.lines.push(truncate(&Line::from(line), self.width, ""));
            let description = Span::styled(option.description.clone(), muted);
            body.indent(2, wrap_words(description, room));
            if active {
                body.focus = Some(start..body.lines.len());
            }
        }

        let active = self.active(page, own);
        let text = self.own_text(page);
        let checked = !text.trim().is_empty();
        let start = body.lines.len();
        if active {
            let bold = Style::new().add_modifier(Modifier::BOLD);
            let rows = self.input_rows(bold, room);
            body.hang(lead(true, own, checked, bold), rows);
            body.focus = Some(start..body.lines.len());
        } else {
            let label = if text.is_empty() {
                OWN_LABEL.into()
            } else {
                text
            };
            let rows = wrap_spans(&[Span::raw(label)], room);
            body.hang(lead(false, own, checked, Style::new()), rows);
        }

        let active = self.active(page, own + 1);
        let last = page + 1 == self.ask.questions.len();
        let label = if last { "Submit" } else { "Next" };
        body.lines.push(if active {
            let label = Span::styled(label, self.theme.bold(Token::Accent));
            Line::from(vec![Span::styled(POINTER, accent), label])
        } else {
            Line::raw(format!("{NO_POINTER}{label}"))
        });
        if active {
            body.focus = Some(body.lines.len() - 1..body.lines.len());
        }
        body
    }

    /// 第 `page` 题自己写的内容；大段粘贴显示成标记。
    fn own_text(&self, page: usize) -> String {
        if page == self.ask.page {
            self.ask.own.text()
        } else {
            self.ask.written(page)
        }
    }

    /// 单选里自己写的那一行显示什么，以及它是不是已经定下的回答。
    fn own_label(&self, page: usize) -> (String, bool) {
        let answer = self.ask.pages[page].answer.as_ref();
        let confirmed = answer.and_then(|answer| answer.text.as_deref());
        let text = self.own_text(page);
        match confirmed {
            Some(answer) if text.is_empty() || text == answer => (format!("{answer} ✔"), true),
            _ if text.is_empty() => (OWN_LABEL.into(), false),
            _ => (text, false),
        }
    }

    /// 正在写的内容，光标处反色。
    fn input_rows(&self, style: Style, room: usize) -> Vec<Line<'static>> {
        let (at, before) = self.ask.own.before_cursor();
        let text = self.ask.own.text();
        let lines = text.split('\n').enumerate();
        lines
            .flat_map(|(index, line)| {
                if index != at {
                    return wrap(&Line::from(Span::styled(line, style)), room);
                }
                let after = &line[before.len()..];
                let under = after.graphemes(true).next().unwrap_or_default();
                let cell = if under.trim().is_empty() {
                    CURSOR_CELL
                } else {
                    under
                };
                let line = Line::from(vec![
                    Span::styled(before, style),
                    Span::styled(cell, style.add_modifier(Modifier::REVERSED)),
                    Span::styled(&after[under.len()..], style),
                ]);
                wrap(&line, room)
            })
            .collect()
    }
}

impl Body {
    /// 第一行接在 `prefix` 后面，其余各行与它对齐。
    fn hang(&mut self, prefix: Vec<Span<'static>>, rows: Vec<Line<'static>>) {
        let width = prefix.iter().map(Span::width).sum();
        let mut prefix = Some(prefix);
        for mut row in rows {
            let lead = prefix
                .take()
                .unwrap_or_else(|| vec![Span::raw(" ".repeat(width))]);
            row.spans.splice(0..0, lead);
            self.lines.push(row);
        }
    }

    fn indent(&mut self, width: usize, rows: Vec<Line<'static>>) {
        for mut row in rows {
            row.spans.insert(0, Span::raw(" ".repeat(width)));
            self.lines.push(row);
        }
    }
}

/// 折行放下；没有内容时一行也不占。
fn wrap_words(text: Span<'static>, room: usize) -> Vec<Line<'static>> {
    if text.content.is_empty() {
        Vec::new()
    } else {
        wrap_spans(&[text], room)
    }
}
