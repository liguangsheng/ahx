// 对照样本里的样式写法，各个生成脚本共用。
import { join } from "node:path";
import { pathToFileURL } from "node:url";

/** 把 Pi 的全局主题换成标记主题，返回 `runs`：一行转义文字拆成 [文字, 样式]。 */
export async function markStyles(modules) {
	const load = (path) => import(pathToFileURL(join(modules, "@earendil-works/pi-coding-agent/dist", path)).href);
	const { setThemeInstance, Theme } = await load("modes/interactive/theme/theme.js");
	const { THEME_TOKENS } = await load("modes/interactive/theme/theme-tokens.js");

	// 标记主题：每个槽位占一个 256 色编号，从转义序列就能认出用的是哪个槽位。
	const TOKENS = Object.keys(THEME_TOKENS);
	const markers = { foreground: {}, background: {} };
	TOKENS.forEach((name, index) => (markers[THEME_TOKENS[name].slot === "background" ? "background" : "foreground"][name] = 16 + index));
	setThemeInstance(new Theme(markers.foreground, markers.background, "truecolor", { name: "markers" }));

	// 把带转义序列的一行拆成 [文字, 样式]，样式例如 "mdHeading/userMessageBg|bi"：
	// 前景/背景槽位，竖线后是 b 粗体、d 暗淡、i 斜体、u 下划线、r 反色、s 删除线。
	const FLAGS = { 1: "b", 2: "d", 3: "i", 4: "u", 7: "r", 9: "s" };
	const CLEARS = { 22: "bd", 23: "i", 24: "u", 25: "", 27: "r", 28: "", 29: "s" };
	const runs = (line) => {
		const result = [];
		let foreground = "";
		let background = "";
		let flags = new Set();
		const apply = (codes) => {
			while (codes.length > 0) {
				const code = codes.shift();
				if (code === 0) [foreground, background, flags] = ["", "", new Set()];
				else if (code === 38) foreground = TOKENS[codes.splice(0, 2)[1] - 16];
				else if (code === 48) background = TOKENS[codes.splice(0, 2)[1] - 16];
				else if (code === 39) foreground = "";
				else if (code === 49) background = "";
				else if (FLAGS[code]) flags.add(FLAGS[code]);
				else if (code in CLEARS) for (const flag of CLEARS[code]) flags.delete(flag);
				else throw new Error(`unexpected SGR ${code} in ${JSON.stringify(line)}`);
			}
		};
		for (const part of line.replace(/\x1b[\]_][^\x07\x1b]*(?:\x07|\x1b\\)/g, "").split(/(\x1b\[[0-9;]*m)/)) {
			const codes = part.match(/^\x1b\[([0-9;]*)m$/)?.[1];
			if (codes !== undefined) {
				apply(codes.split(";").map(Number));
				continue;
			}
			if (!part) continue;
			const style = [background ? `${foreground}/${background}` : foreground, [...flags].sort().join("")].join("|").replace(/\|$/, "");
			const last = result.at(-1);
			if (last?.[1] === style) last[0] += part;
			else result.push([part, style]);
		}
		return result;
	};
	return runs;
}
