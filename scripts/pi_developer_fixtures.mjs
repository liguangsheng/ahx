// 用已安装的 Pi 生成对照样本：node scripts/pi_developer_fixtures.mjs <node_modules 目录>
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

if (!process.argv[2]) {
  throw new Error("Usage: node scripts/pi_developer_fixtures.mjs <pi node_modules>");
}
const packages = resolve(process.argv[2]);
const coding = join(packages, "@earendil-works/pi-coding-agent");
const ai = join(packages, "@earendil-works/pi-ai");
const load = (path) => import(pathToFileURL(path).href);
const { buildSystemPrompt } = await load(join(coding, "dist/core/system-prompt.js"));
const { normalizeContext } = await load(join(ai, "dist/utils/transcript.js"));
const { convertResponsesMessages } = await load(join(ai, "dist/api/openai-responses-shared.js"));
const { convertMessages } = await load(join(ai, "dist/api/openai-completions.js"));
const version = JSON.parse(readFileSync(join(coding, "package.json"), "utf8")).version;
const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const save = (path, cases) => {
  writeFileSync(join(root, path), `${JSON.stringify({ piVersion: version, cases }, null, 2)}\n`);
};

const promptCases = [
  { name: "named_model", tools: "", model: { id: "gpt-fixture", name: "Fixture Model", provider: "gateway" } },
  { name: "model_name_matches_id", tools: "", model: { id: "gpt-fixture", name: "gpt-fixture", provider: "gateway" } },
  {
    name: "custom_prompt_keeps_model_and_context",
    system_prompt: "CUSTOM PREAMBLE",
    append_system_prompt: "CUSTOM APPEND",
    workspace_files: { "AGENTS.md": "ROOT AGENTS\n" },
    model: { id: "gpt-fixture", name: "Fixture Model", provider: "gateway" },
  },
];
for (const item of promptCases) {
  item.expected = buildSystemPrompt({
    customPrompt: item.system_prompt,
    selectedTools: [],
    appendSystemPrompt: item.append_system_prompt,
    cwd: "<WS>",
    model: item.model,
    contextFiles: Object.entries(item.workspace_files ?? {}).map(([path, content]) => ({ path: `<WS>/${path}`, content })),
  }).replace(/\n\n<docs>[\s\S]*?<\/docs>/, "");
}
save("crates/ahx-host/tests/fixtures/pi_developer_prompt.json", promptCases);

const roleCases = [
  { name: "responses_reasoning", api: "openai-responses", reasoning: true },
  { name: "responses_system_fallback", api: "openai-responses", reasoning: true, supportsDeveloperRole: false },
  { name: "responses_non_reasoning", api: "openai-responses", reasoning: false, supportsDeveloperRole: true },
  { name: "responses_thinking_off", api: "openai-responses", reasoning: true, thinking: "off" },
  { name: "completions_gateway", api: "openai-completions", reasoning: true },
  { name: "completions_openai_provider", api: "openai-completions", reasoning: true, provider: "openai" },
  { name: "completions_openai_url", api: "openai-completions", reasoning: true, baseUrl: "https://api.openai.com/v1" },
  { name: "completions_explicit_developer", api: "openai-completions", reasoning: true, supportsDeveloperRole: true },
  { name: "completions_explicit_system", api: "openai-completions", reasoning: true, provider: "openai", supportsDeveloperRole: false },
  { name: "completions_empty_prompt", api: "openai-completions", reasoning: true, systemPrompt: "" },
  { name: "responses_empty_prompt", api: "openai-responses", reasoning: true, systemPrompt: "" },
];
for (const item of roleCases) {
  const model = {
    id: "gpt-fixture", name: "Fixture Model", api: item.api,
    provider: item.provider ?? "gateway",
    baseUrl: item.baseUrl ?? "http://gateway.invalid/v1",
    reasoning: item.reasoning,
    input: ["text"], contextWindow: 4096, maxTokens: 1024,
    cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
    compat: item.supportsDeveloperRole === undefined ? {} : { supportsDeveloperRole: item.supportsDeveloperRole },
  };
  const context = normalizeContext({
    systemPrompt: item.systemPrompt ?? "System instruction.",
    tools: [],
    messages: [{ role: "user", content: "hi", timestamp: 0 }],
  });
  if (item.api === "openai-responses") {
    item.expected = convertResponsesMessages(model, context, new Set(["openai", "openai-codex", "opencode"]));
  } else {
    // 与 Pi 的 getCompat 默认检测保持一致；convertMessages 接收已解析的兼容参数。
    const supportsDeveloperRole = item.supportsDeveloperRole ?? (model.provider === "openai" || model.baseUrl.includes("api.openai.com"));
    item.expected = convertMessages(model, context, { supportsDeveloperRole });
  }
}
save("crates/ahx-openai/tests/fixtures/pi_developer_messages.json", roleCases);
console.log(`Generated developer fixtures from Pi ${version}`);
