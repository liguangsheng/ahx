// 驱动用户写的 Pi 扩展 persistent-memory，生成系统提示词里那一段的对照样本：
//   node scripts/pi_memory_fixtures.mjs <扩展目录> <Pi 的 node_modules 目录>
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

if (!process.argv[3]) throw new Error("Expected the extension and Pi node_modules paths");
const load = (path) => import(pathToFileURL(resolve(path)).href);
const { default: extension } = await load(join(process.argv[2], "index.ts"));
const { buildSystemPromptSections } = await load(
	join(process.argv[3], "@earendil-works/pi-coding-agent/dist/core/system-prompt.js"),
);

const SESSION = "01a2839f-4f67-73c5-85fe-f7360a645825";
const memory = (description, type, body, metadata = "metadata:\n  node_type: memory\n  ") =>
	`---\nname: x\ndescription: ${description}\n${metadata}type: ${type}\n  modified: 2026-12-08T06:47:34.128Z\n---\n\n${body}\n`;

// `files` 写在项目的记忆目录里，写成 `[文字, 次数]` 的是重复这么多遍；`from` 是从项目的哪个子目录启动。
const CASES = [
	{ name: "nothing yet" },
	{ name: "empty index", files: { "MEMORY.md": "" } },
	{
		name: "indexed, relative links",
		from: "src/deep",
		files: {
			"MEMORY.md": "# 索引\n- [不要主动部署](no-auto-deploy.md) — 等明确要求\n- [上级](../shared/x.md)、[当前](./no-auto-deploy.md)、[不是记忆](notes.txt)、[空](.md)\n",
			"no-auto-deploy.md": memory('"不要主动部署"', "feedback", "等用户明确要求。"),
		},
	},
	{
		name: "files the index does not mention",
		files: {
			"MEMORY.md": "- [一](one.md)\n",
			"one.md": memory("一", "project", "正文"),
			"two.md": memory("'二'", "user", "正文"),
			"three-3.x_y.md": memory('"三"', "reference", "正文"),
			// 下面这些不算记忆。
			"Bad Name.md": memory("x", "project", "正文"),
			"no-type.md": memory("x", "other", "正文"),
			"no-body.md": memory("x", "project", ""),
			"plain.md": "没有说明\n",
			"note.txt": "x",
		},
	},
	{
		name: "older layout and windows line ends",
		files: {
			"old.md": memory("旧", "project", "正文", "").replaceAll("  modified", "modified"),
			"crlf.md": memory("回车", "user", "正文").replaceAll("\n", "\r\n"),
		},
	},
	{ name: "long index", files: { "MEMORY.md": ["- 一行摘要，写清适用场景，再补几个字\n", 1200] } },
	{ name: "one long line", files: { "MEMORY.md": ["长", 20_005] } },
	{ name: "not a repository", bare: true, files: { "MEMORY.md": "- [一](one.md)\n" } },
];

const escape = (path) => path.replace(/[^a-zA-Z0-9]/g, "-");
let start;
extension({ on: (event, handler) => event === "before_agent_start" && (start = handler), registerCommand: () => {} });

const cases = [];
for (const { name, from = "", bare = false, files } of CASES) {
	const root = mkdtempSync(join(tmpdir(), "pi-memory-"));
	process.env.PI_MEMORY_ROOT = join(root, "memory");
	const project = join(root, "项目🙂 a.b");
	const cwd = join(project, from);
	mkdirSync(cwd, { recursive: true });
	if (!bare) mkdirSync(join(project, ".git"));
	const directory = join(root, "memory", escape(project), "memory");
	if (files) mkdirSync(directory, { recursive: true });
	for (const [file, text] of Object.entries(files ?? {})) {
		writeFileSync(join(directory, file), Array.isArray(text) ? text[0].repeat(text[1]) : text);
	}

	const options = { cwd, sections: {}, selectedTools: [], contextFiles: [], skills: [] };
	await start({ systemPromptOptions: options }, { cwd, sessionManager: { getSessionId: () => SESSION } });
	const text = buildSystemPromptSections(options).persistent_memory;
	const section = text.replaceAll(root, "<root>").replaceAll(escape(root), "<escaped>");
	// 太长的只记长度和结尾。
	const long = section.length > 5_000;
	cases.push({
		name, from, bare, files: files ?? null,
		...(long ? { length: section.length, end: section.slice(-300) } : { section }),
	});
	rmSync(root, { recursive: true });
}

const output = join(dirname(fileURLToPath(import.meta.url)), "../plugins/ahx-memory/tests/fixtures/pi_memory.json");
writeFileSync(output, `${JSON.stringify({ session: SESSION, cases }, null, 1)}\n`);
console.log(`${cases.length} cases -> ${output}`);
