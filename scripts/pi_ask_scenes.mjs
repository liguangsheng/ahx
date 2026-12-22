// 提问对话框的对照场景：问题、窗口大小和按键。`keys` 每组按键之后记一次画面，最后一组应当结束提问。

const option = (label, description, preview) => ({ label, ...(description === undefined ? {} : { description }), ...(preview ? { preview } : {}) });
const ask = (...questions) => ({ questions });

const CACHE = {
	question: "用哪种缓存策略？",
	header: "Cache",
	options: [
		option("LRU (Recommended)", "淘汰最久没用的，命中率高"),
		option("TTL", "到期就删，写起来最简单，但是热点数据也会被一起删掉，需要另外处理；expired entries are removed lazily on read"),
		option("不缓存", "每次都重新读取"),
	],
};
const FEATURES = {
	question: "要哪些功能？",
	header: "Features",
	multiSelect: true,
	options: [option("搜索", "全文搜索"), option("导出", "导出成 CSV 和 JSON，两种格式都要能再导入回来，字段顺序保持不变，大文件分批写"), option("统计", "按月汇总")],
};
const LAYOUT = {
	question: "界面用哪种布局？",
	header: "Layout",
	options: [
		option("左右分栏", "列表在左，内容在右", "```\n┌──────┬────────────┐\n│ list │ content    │\n│      │            │\n└──────┴────────────┘\n```"),
		option("上下分栏", "列表在上", "## 上下分栏\n\n- 列表占三成\n- 内容占七成，**可以拖动**\n\n```rust\nlet split = 0.3;\n```"),
		option("不分栏", "一次只看一个"),
	],
};
const RELEASE = { question: "什么时候发布？", header: "Release", options: [option("现在", "今天就发"), option("下周", "等测试跑完")] };
const LONG = {
	question: "这个问题的文字很长，会在窄窗口里折成好几行：which of the following migration strategies should we use for the production database?",
	header: "Migration",
	options: [
		option("Blue-green deployment with an online backfill", "两套环境并行，切换时没有停机时间，但是需要双倍的存储空间和一段时间的双写"),
		option("Expand and contract", "先加新列，再迁移数据，最后删旧列；每一步都可以回滚"),
		option("停机迁移", "最简单，凌晨停机半小时"),
		option("Do nothing", "维持现状"),
	],
};
const CODE = {
	question: "用哪个版本？",
	header: "",
	options: [
		option("长的", "三十行", `\`\`\`rust\n${Array.from({ length: 30 }, (_, i) => `let value_${i} = compute(${i}); // 第 ${i} 行`).join("\n")}\n\`\`\``),
		option("短的", "一行", "`let value = 1;`"),
	],
};

export const SCENES = [
	{ name: "single", args: ask(CACHE), keys: [["down"], ["up", "up"], ["up"], ["enter"]] },
	{ name: "digit", args: ask(CACHE), width: 60, keys: [["2"]] },
	{ name: "custom", args: ask(CACHE), width: 60, keys: [["4"], ["'两级缓存 with write-through"], ["newline", "'第二行"], ["left", "left"], ["up"], ["up"], ["down"], ["enter"]] },
	{ name: "custom_wrapped", args: ask(CACHE), width: 40, keys: [["4", "'一段很长的回答要折成好几行才放得下，中间还有 english words 和标点。"], ["left", "left", "left", "left"], ["clear"], ["'短"], ["enter"]] },
	{ name: "blank_is_not_an_answer", args: ask(CACHE), width: 60, keys: [["4", "enter"], ["'  ", "enter"], ["esc"]] },
	{ name: "note", args: ask(CACHE), width: 72, keys: [["n"], ["'只在开发环境用"], ["enter"], ["n", "newline", "'第二行"], ["esc"], ["down", "enter"]] },
	{ name: "note_removed", args: ask(CACHE), width: 72, keys: [["n", "'x", "enter"], ["n", "backspace", "enter"], ["enter"]] },
	{
		name: "several",
		args: ask(LAYOUT, FEATURES, RELEASE),
		width: 120,
		keys: [
			["down"], ["down"], ["up", "enter"], ["space", "down"], ["enter"], ["down", "down"], ["'自己写的"], ["enter"], ["tab"],
			["n"], ["'整体备注", "enter"], ["tab"], ["down"], ["tab"], ["backtab", "backtab"], ["down"], ["down"], ["backtab"], ["1"], ["enter"],
		],
	},
	{ name: "stacked", args: ask(LAYOUT, RELEASE), width: 80, keys: [["down"], ["down"], ["down", "'abc"], ["up"], ["enter"], ["2"], ["down"], ["enter"]] },
	{ name: "short_side_by_side", args: ask(LAYOUT, RELEASE), width: 110, rows: 20, keys: [["down"], ["down"], ["esc"]] },
	{ name: "short_stacked", args: ask(LAYOUT, RELEASE), width: 80, rows: 24, keys: [["down"], ["down"], ["esc"]] },
	{ name: "very_short", args: ask(LAYOUT, RELEASE), width: 80, rows: 12, keys: [["down"], ["down"], ["esc"]] },
	{ name: "long", args: ask(LONG), width: 50, rows: 22, keys: [["down"], ["down"], ["down"], ["down"], ["'x"], ["up", "enter"]] },
	{ name: "long_note", args: ask(LONG), width: 50, rows: 22, keys: [["n", "'一", "newline", "'二", "newline", "'三"], ["enter"], ["enter"]] },
	{ name: "multi", args: ask(FEATURES), width: 72, keys: [["enter"], ["down", "space"], ["enter"], ["up", "up"], ["enter"]] },
	{ name: "multi_nothing", args: ask(FEATURES), width: 72, keys: [["up"], ["enter"]] },
	{ name: "multi_custom", args: ask(FEATURES), width: 72, keys: [["1", "3"], ["4", "'都要"], ["newline", "'尽快", "down"], ["n", "'急", "enter"], ["enter"]] },
	{ name: "collapsed", args: ask(CACHE), width: 72, keys: [["down", "collapse"], ["down", "enter"], ["collapse"], ["esc"]] },
	{ name: "given_up_halfway", args: ask(CACHE, RELEASE), width: 72, keys: [["2"], ["n", "'再想想", "enter"], ["esc"]] },
	{ name: "submitted_blank", args: ask(CACHE, RELEASE), width: 72, keys: [["backtab"], ["down"], ["down"], ["enter"]] },
	{ name: "cancel_button", args: ask(CACHE, RELEASE), width: 72, keys: [["1"], ["backtab", "backtab"], ["up"], ["enter"]] },
	{ name: "only_a_note", args: ask(CACHE, RELEASE), width: 72, keys: [["backtab", "n", "'都不合适", "enter"], ["enter"]] },
	{ name: "long_preview", args: ask(CODE), width: 120, rows: 60, keys: [["down"], ["1"]] },
	{ name: "carriage_returns", args: ask({ question: "一\r\n二", header: "He\rad", options: [option("a\rb", "c\rd", "x\r\ny"), option("z", "")] }), width: 60, keys: [["enter"]] },
	{ name: "encoded", args: { questions: JSON.stringify([RELEASE]) }, width: 60, keys: [["1"]] },
	{ name: "encoded_items", args: { questions: [JSON.stringify({ ...RELEASE, options: RELEASE.options.map((item) => JSON.stringify(item)) })] }, width: 60, keys: [["2"]] },
	{ name: "missing_fields", args: { questions: [{ question: "没有标签", options: [option("甲"), option("乙")] }, { question: "也没有", options: [option("丙"), option("丁")] }] }, width: 60, keys: [["1"], ["2"], ["enter"]] },
];

const pair = [option("一", "1"), option("二", "2")];
const plain = (question, options = pair) => ({ question, header: "H", options });
export const REJECTED = [
	ask(),
	ask(...["1", "2", "3", "4", "5"].map((text) => plain(text))),
	ask(plain("同一个"), plain("同一个")),
	ask(plain("只有一项", [option("一", "1")])),
	ask(plain("保留的名字", [option("Other", "x"), option("Other", "y")])),
	ask(plain("保留的名字", [option("一", "1"), option("Type something.", "y")])),
	ask(plain("保留的名字", [option("Next\r", "1"), option("二", "2")])),
	ask(plain("重复的选项", [option("一", "1"), option("一", "2")])),
];
