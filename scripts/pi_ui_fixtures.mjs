// 用 Pi 自己的界面代码生成对照样本，写进 crates/ahx-cli/tests/fixtures/。
// 用法：node scripts/pi_ui_fixtures.mjs <Pi 的 node_modules 目录>
import { writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { markStyles } from "./pi_ui_styles.mjs";

// 不在终端里运行时，粗体、斜体等样式默认会被关掉。
process.env.FORCE_COLOR = "3";

const modules = resolve(process.argv[2] ?? "");
const load = (path) => import(pathToFileURL(join(modules, "@earendil-works", path)).href);
const output = join(dirname(fileURLToPath(import.meta.url)), "../crates/ahx-cli/tests/fixtures");
const save = (name, value) => writeFileSync(join(output, name), `${JSON.stringify(value, null, 1)}\n`);

const rgb = (hex) => ({ r: parseInt(hex.slice(1, 3), 16), g: parseInt(hex.slice(3, 5), 16), b: parseInt(hex.slice(5, 7), 16) });

// ---- system 主题：各种终端配色下的整套颜色 ----

const PALETTES = {
	xterm: "#000000 #cd0000 #00cd00 #cdcd00 #0000ee #cd00cd #00cdcd #e5e5e5 #7f7f7f #ff0000 #00ff00 #ffff00 #5c5cff #ff00ff #00ffff #ffffff",
	mocha: "#45475a #f38ba8 #a6e3a1 #f9e2af #89b4fa #f5c2e7 #94e2d5 #bac2de #585b70 #f38ba8 #a6e3a1 #f9e2af #89b4fa #f5c2e7 #94e2d5 #a6adc8",
	solarized: "#073642 #dc322f #859900 #b58900 #268bd2 #d33682 #2aa198 #eee8d5 #002b36 #cb4b16 #586e75 #657b83 #839496 #6c71c4 #93a1a1 #fdf6e3",
	gray: "#222222 #555555 #666666 #777777 #888888 #999999 #aaaaaa #bbbbbb #444444 #5a5a5a #6a6a6a #7a7a7a #8a8a8a #9a9a9a #ababab #eeeeee",
};
const TERMINALS = [
	["#101c1b", "#e6dcc4", "mocha"],
	["#1e1e2e", "#cdd6f4", "mocha"],
	["#eff1f5", "#4c4f69", "mocha"],
	["#002b36", "#839496", "solarized"],
	["#fdf6e3", "#657b83", "solarized"],
	["#000000", "#ffffff", "xterm"],
	["#ffffff", "#000000", "xterm"],
	["#282828", undefined, "xterm"],
	["#1d1f21", "#c5c8c6", "gray"],
	["#777777", "#ffffff", "xterm"],
	["#808080", "#101010", undefined],
	["#5f5f5f", "#707070", "mocha"],
	["#0b0e14", "#bfbdb6", undefined],
	["#fafafa", undefined, undefined],
	[undefined, "#ffffff", undefined],
];

const { generateSystemThemeColors } = await load("pi-coding-agent/dist/modes/interactive/theme/system-theme.js");
const systemThemes = TERMINALS.map(([background, foreground, name]) => {
	const palette = name && PALETTES[name].split(" ");
	const { colors, dim } = generateSystemThemeColors({
		background: background && rgb(background),
		foreground: foreground && rgb(foreground),
		palette: palette?.map(rgb),
	});
	return { background, foreground, palette, colors, dim };
});

const { initTheme, getResolvedThemeColors } = await load("pi-coding-agent/dist/modes/interactive/theme/theme.js");
save("pi_theme.json", {
	system: systemThemes,
	dark: getResolvedThemeColors("dark"),
	light: getResolvedThemeColors("light"),
});

// ---- 按词比较 ----

const PAIRS = [
	["foo bar baz", "foo baz"],
	["foo bar baz", "foo qux baz"],
	["foo baz", "foo bar baz"],
	["let x = 1;", "let y = 2;"],
	['"retries" => retries = value.trim().parse().unwrap(),', '"retries" => retries = value.trim().parse().unwrap_or(0),'],
	["fn parse(text: &str) -> Config {", "pub fn parse(text: &str) -> Result<Config, Error> {"],
	["a  b   c", "a b c d"],
	["return value", "return   other value"],
	["读取配置文件", "读取用户配置"],
	["第 1 项，共 3 项", "第 2 项，共 4 项"],
	["one two three four", "zero one three four five"],
	["x", "y"],
	["foo(bar, baz)", "foo(baz)"],
	["last word", "last"],
	["first word", "word"],
	["same text", "same text"],
	["a.b.c.d", "a.x.c.y"],
	["héllo wörld", "héllo world"],
	["if (a && b) {", "if (a || b) {"],
	["", "added words"],
	["removed words", ""],
	["tab\tsep value", "tab sep\tvalue"],
];
const { diffWords } = await import(pathToFileURL(join(modules, "diff/libesm/index.js")).href);
const wordCases = PAIRS.map(([before, after]) => ({
	before,
	after,
	changes: diffWords(before, after).map(({ added, removed, value }) => `${added ? "+" : removed ? "-" : "="}${value}`),
}));
writeFileSync(join(output, "../../../ahx-diff/tests/words.json"), `${JSON.stringify(wordCases, null, 1)}\n`);

// ---- 代码高亮 ----

const CODE = {
	rust: `use std::{fs, io};\n\n/// 文档\n#[derive(Debug, Clone)]\npub(crate) struct Config<'a> {\n    pub name: &'a str,\n    retries: u32,\n}\n\nimpl Config<'_> {\n    pub async fn parse(&mut self, text: &str) -> Result<Self, io::Error> {\n        // 注释\n        let mut count = 0x1f + 3.5;\n        let path = "a\\n{x}";\n        if text.len() > MAX && true {\n            return Err(io::Error::other(format!("bad {count}")));\n        }\n        Ok(Self { name: text, retries: count as u32 })\n    }\n}\n`,
	typescript: `import { readFile } from "node:fs";\n\nexport interface Options<T> {\n  name?: string;\n  retries: number;\n}\n\n/** doc */\nexport async function load(path: string, opts: Options<number> = {}): Promise<void> {\n  const text = await readFile(path, "utf-8"); // read\n  const re = /a+b/gi;\n  if (text === null || !opts.name) throw new Error(\`bad \${path}\`);\n  return items.map((x) => x.id + 1);\n}\n\nclass Foo extends Bar {\n  private x = undefined;\n  constructor() { super(); this.x = true; }\n}\n`,
	python: `import os\nfrom typing import List\n\n@decorator\nclass Foo(Base):\n    """doc"""\n    def run(self, x: int = 3, *args) -> List[str]:\n        # note\n        value = f"a {x}"\n        if x is None and not self.ok:\n            raise ValueError("bad")\n        return [str(i) for i in range(10)]\n\nprint(len("abc"), True)\n`,
	bash: `#!/bin/bash\nset -euo pipefail\n# note\nfor f in *.rs; do\n  echo "file $f" | grep -v 'x' > out.txt\ndone\nif [ -n "$HOME" ]; then exit 1; fi\nfoo() { local a=1; return 0; }\ngit commit -m "msg" --amend\n`,
	toml: `[package]\nname = "ahx"\nversion = "0.1.0"\ncount = 3\nflag = true\n\n[dependencies]\nserde = { version = "1", features = ["derive"] }\n# note\n`,
	json: `{\n  "name": "x",\n  "count": 3,\n  "ok": true,\n  "none": null,\n  "list": [1, "a"]\n}\n`,
	yaml: `name: ci\non:\n  push:\n    branches: [main]\njobs:\n  build:\n    runs-on: ubuntu-latest # note\n    steps:\n      - run: echo "hi"\n        count: 3\n        ok: true\n`,
	go: `package main\n\nimport "fmt"\n\ntype Config struct {\n\tName string\n}\n\nfunc (c *Config) Run(x int) error {\n\t// note\n\tfmt.Println("hi", x+1)\n\tif x == nil { return nil }\n\treturn errors.New("bad")\n}\n`,
	diff: `--- a/x.rs\n+++ b/x.rs\n@@ -1,3 +1,3 @@\n context\n-old line\n+new line\n`,
	html: `<!-- note -->\n<div class="a" id=x>\n  <p>text &amp; more</p>\n</div>\n`,
	css: `.a:hover > #b {\n  color: #fff;\n  margin: 0 10px;\n}\n`,
	sql: `SELECT id, COUNT(*) FROM users WHERE name = 'x' AND age > 3 -- note\n`,
	c: `#include <stdio.h>\nint main(int argc, char **argv) {\n  /* note */\n  printf("%d\\n", argc + 1);\n  return 0;\n}\n`,
};

const { highlightCode } = await load("pi-coding-agent/dist/modes/interactive/theme/theme.js");
const { loadAllHighlightLanguages } = await load("pi-coding-agent/dist/utils/syntax-highlight.js");
await loadAllHighlightLanguages();

const runs = await markStyles(modules);
save("pi_highlight.json", Object.fromEntries(
	Object.entries(CODE).map(([language, code]) => [language, { code, lines: highlightCode(code, language).map(runs) }]),
));

// ---- 换行与 Markdown ----

const { Markdown, wrapTextWithAnsi, setCapabilities, setKeybindings } = await load("pi-tui/dist/index.js");
const { getMarkdownTheme, theme } = await load("pi-coding-agent/dist/modes/interactive/theme/theme.js");
setCapabilities({ images: null, trueColor: true, hyperlinks: false });
const { KeybindingsManager } = await load("pi-coding-agent/dist/core/keybindings.js");
setKeybindings(new KeybindingsManager());

const WRAPS = [
	["the quick brown fox jumps over the lazy dog", 10],
	["exactly ten", 11],
	["one  two   three    four", 6],
	["    indented code stays indented", 12],
	["averyveryverylongword and more", 8],
	["short averyveryverylongword", 8],
	["中文按字断行，标点也算一个字。", 7],
	["混排 English 和中文 words 一起", 10],
	["中文后面跟着verylongenglishword", 9],
	["a中b文c", 2],
	["trailing spaces      ", 10],
	["emoji 👨‍👩‍👧 family 🎉🎉🎉", 8],
	["https://example.com/a/very/long/path?x=1", 16],
	["日本語とかなカナ。한국어 텍스트", 9],
	["x", 1],
	["中", 1],
	["", 5],
];
save("pi_wrap.json", WRAPS.map(([text, width]) => ({ text, width, lines: wrapTextWithAnsi(text, width) })));

const { wordWrapLine } = await load("pi-tui/dist/components/editor.js");
// 宽度 1 放不下汉字，Pi 会无限递归，跳过。
save("pi_editor_wrap.json", WRAPS.filter(([text, width]) => text && width > 1).map(([text, width]) => ({
	text,
	width,
	rows: wordWrapLine(text, width).map((chunk) => chunk.text),
})));

const DOCUMENTS = (await import("./pi_ui_documents.mjs")).DOCUMENTS;
const STYLES = {
	assistant: [undefined, undefined],
	user: [{ color: (text) => theme.fg("userMessageText", text) }, { preserveOrderedListMarkers: true, preserveBackslashEscapes: true }],
	thinking: [{ color: (text) => theme.fg("thinkingText", text), italic: true }, undefined],
};
const VARIANTS = [["assistant", 72], ["assistant", 28], ["user", 50], ["thinking", 50]];
// 很窄的单元格里文字带颜色时，Pi 会在长单词前多折出一个空行，这种情况不作对照。
const comparable = (name, style) => name !== "wide_table" || style === "assistant";
save("pi_markdown.json", Object.entries(DOCUMENTS).flatMap(([name, text]) =>
	VARIANTS.filter(([style]) => comparable(name, style)).map(([style, width]) => ({
		name,
		text,
		style,
		width,
		lines: new Markdown(text, 0, 0, getMarkdownTheme(), ...STYLES[style]).render(width).map((line) => runs(line.trimEnd())),
	})),
));

// ---- edit 的 diff ----

const DIFFS = [
	[" 1 fn main() {", "-2     let x = 1;", "+2     let y = 1;", " 3 }"],
	["-1 one", "-2 two", "+1 uno", "+2 dos", " 3 end"],
	["   ...", " 10 context", "+11 added only", " 12 \ttabbed", "   ..."],
	["-  7 \t\"retries\" => value.unwrap(),", "+  7 \t\"retries\" => value.unwrap_or(0),"],
	["-1 a", "+1   a b", "+2 c"],
	["- 9 gone", " 10 stay", "+11 new"],
	["-1 ", "+1 filled", "--- odd line"],
].map((lines) => lines.join("\n"));
const { renderDiff } = await load("pi-coding-agent/dist/modes/interactive/components/diff.js");
save("pi_diff.json", DIFFS.map((diff) => ({ diff, lines: renderDiff(diff).split("\n").map(runs) })));

// 计时器会让进程一直活着。
process.exit(0);
