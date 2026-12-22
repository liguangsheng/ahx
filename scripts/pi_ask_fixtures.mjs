// 驱动原扩展生成提问工具和对话框的对照样本：
//   node scripts/pi_ask_fixtures.mjs <@juicesharp/rpiv-ask-user-question 目录> <Pi 的 node_modules 目录>
import { writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { markStyles } from "./pi_ui_styles.mjs";

// 不在终端里运行时，粗体、斜体等样式默认会被关掉。
process.env.FORCE_COLOR = "3";
if (!process.argv[3]) throw new Error("Expected the extension and Pi node_modules paths");
const root = resolve(process.argv[2]);
const modules = resolve(process.argv[3]);
const pi = join(modules, "@earendil-works");
const load = (path) => import(pathToFileURL(join(pi, path)).href);

// 同 Pi 的扩展加载器：这几个包解析到 Pi 自己的那一份。
const { createJiti } = createRequire(join(root, "package.json"))("jiti");
const typebox = createRequire(join(pi, "pi-coding-agent/package.json"));
const jiti = createJiti(join(root, "x/"), {
	alias: {
		"typebox/value": typebox.resolve("typebox/value"),
		"typebox/compile": typebox.resolve("typebox/compile"),
		typebox: typebox.resolve("typebox"),
		"@earendil-works/pi-tui": join(pi, "pi-tui/dist/index.js"),
		"@earendil-works/pi-coding-agent": join(pi, "pi-coding-agent/dist/index.js"),
	},
});

const runs = await markStyles(modules);
const { theme } = await load("pi-coding-agent/dist/modes/interactive/theme/theme.js");
const { KeybindingsManager } = await load("pi-coding-agent/dist/core/keybindings.js");
const { setCapabilities, setKeybindings } = await load("pi-tui/dist/index.js");
const keybindings = new KeybindingsManager();
setKeybindings(keybindings);
setCapabilities({ images: null, trueColor: true, hyperlinks: false });

const { registerAskUserQuestionTool } = await jiti.import(join(root, "ask-user-question.ts"));
let tool;
registerAskUserQuestionTool({ events: { on: () => () => {}, emit: () => {} }, on: () => {}, registerTool: (value) => (tool = value) });

const { SCENES, REJECTED } = await import("./pi_ask_scenes.mjs");

// `'文字` 逐字输入，其余是键名。
const KEYS = {
	up: "\x1b[A", down: "\x1b[B", left: "\x1b[D", right: "\x1b[C", enter: "\r", tab: "\t", backtab: "\x1b[Z", esc: "\x1b",
	space: " ", newline: "\x1b[13;2u", backspace: "\x7f", collapse: "\x1d", clear: "\x15",
};
const press = (component, key) => {
	for (const data of key.startsWith("'") ? [...key.slice(1)] : [KEYS[key] ?? key]) component.handleInput(data);
};
// Pi 先用标记包住光标，输出时才换成反色。
const reversed = (line) => line.replaceAll("\x1b_pi:fc\x07", "\x1b[7m").replaceAll("\x1b_pi:/fc\x07", "\x1b[27m");
const draw = (lines) => lines.map((line) => runs(reversed(line).replaceAll("\u00a0", " ").trimEnd()));

/** 走一遍完整流程：解析参数、弹出对话框、按键、得到结果。每组按键之后记一次画面。 */
async function run({ args, keys = [], width = 100, rows = 40 }) {
	const steps = [];
	let result;
	const custom = (factory) =>
		new Promise((done) => {
			const tui = { terminal: { columns: width, rows }, requestRender() {} };
			const finish = (value) => {
				result = value;
				done(value);
			};
			const component = factory(tui, theme, keybindings, finish);
			steps.push({ keys: [], lines: draw(component.render(width)) });
			for (const group of keys) {
				for (const key of group) press(component, key);
				if (!result) steps.push({ keys: group, lines: draw(component.render(width)) });
			}
			if (!result) throw new Error(`still open: ${JSON.stringify(keys)}`);
		});
	const ctx = { hasUI: true, cwd: "/", isProjectTrusted: () => false, ui: { custom, notify() {} } };
	const params = tool.prepareArguments(args);
	const output = await tool.execute("call", params, undefined, undefined, ctx);
	const questions = params.questions.map(asAsked);
	return { questions, steps, last: keys.at(-1), reply: result && replyOf(result, questions), text: output.content[0].text, details: output.details };
}

/** 对话框拿到的问题，字段名同 ahx。 */
function asAsked({ question, header = "", options, multiSelect = false }) {
	const tidy = (text) => text.replace(/\r\n/g, "\n").replace(/\r/g, "");
	return {
		header: tidy(header),
		text: tidy(question),
		options: options.map(({ label, description = "", preview }) => ({ label: tidy(label), description: tidy(description), preview: preview ? tidy(preview) : null })),
		multiple: multiSelect,
	};
}

/** 回答改写成 ahx 的形式：选项用下标，没答的题是 null。 */
function replyOf({ answers, cancelled, globalNote }, questions) {
	return {
		answers: questions.map((question, index) => {
			const answer = answers.find((item) => item.questionIndex === index);
			if (!answer) return null;
			const labels = answer.kind === "option" ? [answer.answer] : (answer.selected ?? []);
			return {
				chosen: labels.map((label) => question.options.findIndex((option) => option.label === label)),
				text: answer.kind === "option" ? null : answer.answer,
				note: answer.notes ?? null,
			};
		}),
		note: globalNote ?? null,
		cancelled,
	};
}

// 一段 [文字, 样式] 写在一行里，文件小一半。
const compact = (json) => json.replace(/\[\n\s+("(?:[^"\\]|\\.)*"),\n\s+("(?:[^"\\]|\\.)*")\n\s+\]/g, "[$1, $2]");
const save = (path, value) => writeFileSync(join(dirname(fileURLToPath(import.meta.url)), "..", path), `${compact(JSON.stringify(value, null, 1))}\n`);
const played = [];
for (const scene of SCENES) played.push({ ...scene, ...(await run(scene)) });
const rejected = [];
for (const args of REJECTED) {
	const { text, details } = await run({ args });
	rejected.push({ args, reply: null, text, details });
}

save("plugins/ahx-ask/tests/fixtures/pi_ask.json", {
	tool: {
		name: tool.name,
		description: tool.description,
		parameters: tool.parameters,
		snippet: tool.promptSnippet,
		guidelines: tool.promptGuidelines,
	},
	calls: [...played.map(({ args, reply, text, details }) => ({ args, reply, text, details })), ...rejected],
});

// 对话流里的记录。避开 Pi 的两处瑕疵：截断后省略号后面缺一块底色；参数里的 `\r` 原样输出。
const { ToolExecutionComponent } = await load("pi-coding-agent/dist/modes/interactive/components/tool-execution.js");
const receipt = ({ args, text, details }, width, expanded) => {
	const block = new ToolExecutionComponent(tool.name, "call", args, {}, tool, { requestRender() {} }, "/");
	block.setArgsComplete?.();
	block.markExecutionStarted?.();
	if (text) block.updateResult({ content: [{ type: "text", text }], details, isError: false });
	block.setExpanded(expanded);
	return { args, text: text ?? null, details: details ?? null, width, expanded, lines: draw(block.render(width)) };
};
save("crates/ahx-cli/tests/fixtures/pi_ask.json", {
	scenes: played.map(({ name, questions, width = 100, rows = 40, steps, last, reply }) => ({ name, questions, width, rows, steps, last, reply })),
	receipts: [
		receipt({ args: played[0].args }, 72, false),
		...played.filter(({ name }) => name !== "carriage_returns").flatMap((scene) => [receipt(scene, 72, false), receipt(scene, 50, true)]),
		...rejected.slice(0, 1).map((call) => receipt(call, 72, false)),
	],
});
process.exit(0);
