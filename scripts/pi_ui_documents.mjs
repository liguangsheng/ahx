// 对照 Markdown 排版用的文档，一篇覆盖一类写法。
const lines = (...parts) => parts.join("\n");

export const DOCUMENTS = {
	inline: lines(
		"普通 **粗体** *斜体* ***粗斜*** ~~删除~~ `code` 结尾。",
		"",
		"**结论：**后文不空格，**“引号”**也行；a**b**c 和 snake_case_name 不变。",
		"",
		"**bold `code` bold** and *it `code` it*",
		"",
		"not ~single~ but ~~double~~, 2 * 3 * 4, 5 < 6 && 7 > 3",
	),
	links: lines(
		"[文档](https://example.com/docs) 和 [相对](src/main.rs) 与 <https://a.b/c>。",
		"",
		"裸链接 https://example.com/x?a=1&b=2，后面是正文；(see https://example.com/y).",
		"",
		"www.example.com and mail me@example.com now",
		"",
		"[mail](mailto:me@example.com) ![图片](https://x.y/z.png) [ref][one] **[粗链接](https://a.b)**",
		"",
		"[one]: https://ref.example.com",
	),
	headings: lines(
		"# 一级 `code`", "## 二级 **粗**", "### 三级 *斜* 和 [链接](https://a.b) 后文", "#### 四级",
		"正文紧跟标题", "# 标题紧跟正文", "", "Setext", "===", "", "Second", "---", "", "尾",
	),
	paragraphs: lines(
		"第一行", "第二行软换行", "    缩进保留", "", "", "两个空行只算一个  ", "硬换行\\", "反斜杠换行", "",
		"   段首缩进", "", "The quick brown fox jumps over the lazy dog while 中文和英文混排时按字断行，没有空格也可以。",
	),
	lists: lines(
		"前文", "- 一", "- 二 `code` **粗**", "  续行", "    - 嵌套一", "    - 嵌套二很长很长很长很长很长很长很长很长很长很长", "        1. 三层", "- 三", "",
		"3. three", "4. four", "9. nine", "", "* star", "+ plus", "",
		"- [ ] 待办", "- [x] 完成的任务", "", "1) paren", "2) paren", "## 标题紧跟列表",
	),
	loose: lines(
		"- 松散一", "", "- 松散二", "", "  第二段", "", "  ```rust", "  let x = 1;", "  ```", "", "- 松散三", "",
		"1. one", "", "   - inner", "   - inner two", "", "2. two", "", "-", "- after empty", "", "结尾",
	),
	code: lines(
		"文字", "```rust", "fn main() {", "\tlet x = \"a very long string literal that needs wrapping at narrow widths\";", "}", "```", "紧跟的正文", "",
		"```nosuchlang", "raw *text*", "```", "", "~~~", "tilde", "~~~", "", "    indented code", "      more", "", "```", "```", "", "end",
	),
	streaming: lines("正在写", "", "```rust", "let a = 1;", "let b = 2;", "``"),
	unclosed: lines("- item", "", "  ```python", "  x = 1"),
	quotes: lines(
		"> 引用 **粗** `code` [链接](https://a.b)", "> 第二行", "", "> 外层", ">", "> > 内层", "> > - 列表", ">", "> ```rust", "> let x = 1;", "> ```", "正文懒续行", "",
		"> 紧跟", "# 标题", "", "> 引用里的长文字会在边线右侧换行，每一行前面都有竖线，直到结束。", "",
	),
	rules: lines("上", "", "---", "", "下", "***", "再下", "", "- - -"),
	table: lines(
		"| 名称 | 说明 | N |", "| --- | :-: | --: |", "| `a` | **粗体** 和普通 | 1 |", "| 很长的名称在这里 | A description that is long enough to wrap in narrow terminals | 23 |", "| 缺列 |",
		"", "表格之后",
	),
	wide_table: lines(
		"| File | Purpose | Lines | Status | Owner | Notes |", "|---|---|---|---|---|---|",
		"| crates/ahx-core/src/session/compaction.rs | 压缩会话 | 1234 | done | core | needs a follow-up to handle very large tool results |",
		"| a | b | c | d | e | f |", "后文紧跟表格",
	),
	html: lines(
		"<details>", "<summary>标题</summary>", "", "内容 <b>粗</b> <br> 换行", "", "</details>", "", "<!-- hidden -->", "", "a <!-- c --> b", "", "&amp; &lt;tag&gt; &nbsp;| \\* \\_ \\# \\`",
	),
	answer: lines(
		"已经改好，`make verify` 通过。", "", "**改了什么**", "", "1. `src/config.rs`：重试次数改用 `unwrap_or`，不再崩溃。", "2. `README.md` 补了说明：", "   - 默认值", "   - 示例", "", "```toml", "[retry]", "count = 3", "```", "",
		"| 项 | 之前 | 现在 |", "|---|---|---|", "| 空值 | 崩溃 | 用默认值 |", "", "> 注意：旧配置不用改。", "", "下一步可以跑 `cargo test -p app`。",
	),
};
