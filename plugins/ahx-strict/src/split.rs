//! 把一段 shell 文本拆成一条条简单命令。只认常见写法，认不出的宁可漏掉。

/// 命令里套命令，再深就不看了：真有人这么写的不过两三层，一直跟下去会把栈用完。
pub(crate) const DEEPEST: usize = 8;

/// 一条简单命令。例：`X=1 git push > log` 的 words 是 X=1、git、push。
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Simple {
    /// 去掉了引号、重定向和注释。
    pub(crate) words: Vec<String>,
    /// heredoc 的正文，例：喂给 psql 的 SQL。
    pub(crate) stdin: String,
    /// 原文，给用户看。
    pub(crate) text: String,
}

/// `$(…)` 里的也算，排在它外面那条的前面。
pub(crate) fn split(script: &str) -> Vec<Simple> {
    let script: Vec<char> = script.chars().collect();
    Splitter::new(&script, 0).run()
}

struct Splitter<'a> {
    script: &'a [char],
    depth: usize,
    found: Vec<Simple>,
    words: Vec<String>,
    /// 正在读的词；空串也算一个词，例：`''`。
    word: Option<String>,
    /// 当前这条从哪里开始。
    from: usize,
    /// 刚读到重定向，下一个词是文件名。
    redirected: bool,
    /// 当前这条的 heredoc 标记，正文从下一行开始。
    marks: Vec<String>,
    /// 这一行里的 heredoc：标记，和它归第几条命令。
    waiting: Vec<(String, usize)>,
}

impl<'a> Splitter<'a> {
    fn new(script: &'a [char], depth: usize) -> Self {
        Self {
            script,
            depth,
            found: Vec::new(),
            words: Vec::new(),
            word: None,
            from: 0,
            redirected: false,
            marks: Vec::new(),
            waiting: Vec::new(),
        }
    }

    fn run(mut self) -> Vec<Simple> {
        let mut at = 0;
        while let Some(&next) = self.script.get(at) {
            at = self.step(at, next) + 1;
        }
        self.end_command(self.script.len());
        self.found
    }

    fn peek(&self, at: usize) -> Option<char> {
        self.script.get(at).copied()
    }

    /// 读 `at` 处的字符，返回读到了哪里。
    fn step(&mut self, at: usize, next: char) -> usize {
        match next {
            '\\' => {
                if let Some(escaped) = self.peek(at + 1).filter(|escaped| *escaped != '\n') {
                    self.word().push(escaped);
                }
                at + 1
            }
            '\'' => {
                let end = closing(self.script, at + 1, '\'');
                let quoted = &self.script[at + 1..end];
                self.word().extend(quoted);
                end
            }
            '"' => {
                let end = closing(self.script, at + 1, '"');
                let quoted = &self.script[at + 1..end];
                self.substitutions(quoted);
                self.word().push_str(&unescaped(quoted));
                end
            }
            '`' => {
                let end = closing(self.script, at + 1, '`');
                self.nested(at + 1, end);
                self.keep(at, end)
            }
            '$' if self.peek(at + 1) == Some('(') && self.peek(at + 2) != Some('(') => {
                let end = paren(self.script, at + 2);
                self.nested(at + 2, end);
                self.keep(at, end)
            }
            '#' if self.word.is_none() => self.line_end(at) - 1,
            '<' if self.peek(at + 1) == Some('<') && self.peek(at + 2) != Some('<') => {
                self.end_word();
                let (mark, end) = heredoc_mark(self.script, at + 2);
                self.marks.extend(mark);
                end - 1
            }
            '<' | '>' => {
                // 例：2> 的 2 不是参数，后面的文件名也不是。
                let descriptor =
                    |word: &String| word.len() == 1 && word.as_bytes()[0].is_ascii_digit();
                self.word.take_if(|word| descriptor(word));
                self.end_word();
                self.redirected = true;
                let marks = self.script[at + 1..].iter();
                at + marks.take_while(|next| "<>&|".contains(**next)).count()
            }
            '&' if self.peek(at + 1) == Some('>') => {
                self.end_word();
                at
            }
            '\n' => {
                self.end_command(at);
                let end = self.heredocs(at);
                self.from = end + 1;
                end
            }
            ';' | '&' | '|' | '(' | ')' => {
                self.end_command(at);
                at
            }
            next if next.is_whitespace() => {
                self.end_word();
                at
            }
            next => {
                self.word().push(next);
                at
            }
        }
    }

    fn word(&mut self) -> &mut String {
        self.word.get_or_insert_default()
    }

    /// `$(…)` 原样留在词里：外面那条命令看得出参数是算出来的。
    fn keep(&mut self, start: usize, end: usize) -> usize {
        let end = end.min(self.script.len().saturating_sub(1));
        let text = &self.script[start..=end];
        self.word().extend(text);
        end
    }

    fn nested(&mut self, start: usize, end: usize) {
        if self.depth < DEEPEST {
            let inner = Splitter::new(&self.script[start..end], self.depth + 1);
            self.found.extend(inner.run());
        }
    }

    /// 双引号里的 `$(…)` 照样会执行。
    fn substitutions(&mut self, quoted: &[char]) {
        let mut at = 0;
        while at + 1 < quoted.len() {
            let opens =
                quoted[at] == '$' && quoted[at + 1] == '(' && quoted.get(at + 2) != Some(&'(');
            if !opens {
                at += 1;
                continue;
            }
            let end = paren(quoted, at + 2);
            if self.depth < DEEPEST {
                let inner = Splitter::new(&quoted[at + 2..end], self.depth + 1);
                self.found.extend(inner.run());
            }
            at = end;
        }
    }

    fn end_word(&mut self) {
        if let Some(word) = self.word.take()
            && !std::mem::take(&mut self.redirected)
        {
            self.words.push(word);
        }
    }

    fn end_command(&mut self, at: usize) {
        self.end_word();
        self.redirected = false;
        let marks = std::mem::take(&mut self.marks);
        if !self.words.is_empty() {
            let owner = self.found.len();
            self.waiting
                .extend(marks.into_iter().map(|mark| (mark, owner)));
            self.found.push(Simple {
                words: std::mem::take(&mut self.words),
                stdin: String::new(),
                text: self.script[self.from..at].iter().collect(),
            });
        }
        self.from = at + 1;
    }

    /// `at` 是换行。读掉接在后面的 heredoc 正文，返回读到了哪里。
    fn heredocs(&mut self, at: usize) -> usize {
        let mut at = at;
        for (mark, owner) in std::mem::take(&mut self.waiting) {
            let start = (at + 1).min(self.script.len());
            let mut line = start;
            loop {
                let end = self.line_end(line);
                let text: String = self.script[line..end].iter().collect();
                let closed = text.trim() == mark;
                if closed || end == self.script.len() {
                    let stop = if closed { line } else { end };
                    self.found[owner].stdin.extend(&self.script[start..stop]);
                    at = end;
                    break;
                }
                line = end + 1;
            }
        }
        at
    }

    /// `at` 所在这一行的换行在哪里，没有就是结尾。
    fn line_end(&self, at: usize) -> usize {
        let rest = self.script[at..].iter();
        at + rest.take_while(|next| **next != '\n').count()
    }
}

/// 从 `at` 起找配对的引号，单引号以外跳过转义；没有配对就到结尾。
fn closing(text: &[char], mut at: usize, quote: char) -> usize {
    while let Some(&next) = text.get(at) {
        if next == quote {
            return at;
        }
        at += if next == '\\' && quote != '\'' { 2 } else { 1 };
    }
    text.len()
}

/// 从 `at` 起找配对的右括号；没有配对就到结尾。
fn paren(text: &[char], mut at: usize) -> usize {
    let mut depth = 1;
    while let Some(&next) = text.get(at) {
        match next {
            '\\' => at += 1,
            '\'' | '"' => at = closing(text, at + 1, next),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return at;
                }
            }
            _ => {}
        }
        at += 1;
    }
    text.len()
}

/// 双引号里只有这几个字符前面的反斜杠是转义。
fn unescaped(quoted: &[char]) -> String {
    let mut text = String::new();
    let mut quoted = quoted.iter().copied().peekable();
    while let Some(next) = quoted.next() {
        let escaped = quoted.next_if(|after| next == '\\' && "\"\\$`".contains(*after));
        text.push(escaped.unwrap_or(next));
    }
    text
}

/// `<<` 后面的标记，例：`<<-'SQL'` 的是 SQL；连同读到了哪里。
fn heredoc_mark(script: &[char], at: usize) -> (Option<String>, usize) {
    let skip = |at: usize, wanted: fn(&char) -> bool| {
        at + script[at.min(script.len())..]
            .iter()
            .take_while(|next| wanted(next))
            .count()
    };
    let dash = usize::from(script.get(at) == Some(&'-'));
    let start = skip(at + dash, |next| next.is_whitespace());
    let quote = script.get(start).filter(|next| "'\"".contains(**next));
    let start = start + usize::from(quote.is_some());
    let end = skip(start, |next| {
        next.is_alphanumeric() || "_.-".contains(*next)
    });
    if end == start || (quote.is_some() && script.get(end) != quote) {
        return (None, at);
    }
    let mark = script[start..end].iter().collect();
    (Some(mark), end + usize::from(quote.is_some()))
}
