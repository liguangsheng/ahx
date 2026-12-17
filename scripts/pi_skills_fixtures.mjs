// 生成完整 tools + skills + model 提示词对照：node scripts/pi_skills_fixtures.mjs <Pi node_modules>
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

if (!process.argv[2]) throw new Error("Expected Pi node_modules path");
const coding = join(resolve(process.argv[2]), "@earendil-works/pi-coding-agent");
const load = (path) => import(pathToFileURL(path).href);
const { buildSystemPrompt } = await load(join(coding, "dist/core/system-prompt.js"));
const { loadSkills } = await load(join(coding, "dist/core/skills.js"));
const { createAllToolDefinitions } = await load(join(coding, "dist/core/tools/index.js"));
const version = JSON.parse(readFileSync(join(coding, "package.json"), "utf8")).version;
const instructions = "---\nname: inspect\ndescription: 'Inspect <files> & \"changes\" when reviewing.'\n---\nPRIVATE SKILL BODY\n";
const model = { id: "gpt-fixture", name: "Fixture Model", provider: "gateway" };
const cases = [
  { name: "default_tools_skills_and_model", global_files: { "skills/inspect/SKILL.md": instructions } },
  { name: "bash_reader_skills", tools: "bash", global_files: { "skills/inspect/SKILL.md": instructions } },
  { name: "no_reader_hides_skills", tools: "write", global_files: { "skills/inspect/SKILL.md": instructions } },
  {
    name: "custom_system_keeps_skills_but_replaces_tools", system_prompt: "CUSTOM PREAMBLE",
    global_files: { "skills/inspect/SKILL.md": instructions },
  },
  {
    name: "append_keeps_default_tools_and_project_skills", trusted: true,
    append_system_prompt: "CUSTOM ADDENDUM",
    workspace_files: { "AGENTS.md": "PROJECT GUIDANCE\n" },
    project_files: { "skills/inspect/SKILL.md": instructions },
  },
  {
    name: "no_context_files_keeps_skills", no_context_files: true,
    global_files: { "skills/inspect/SKILL.md": instructions },
    workspace_files: { "AGENTS.md": "SHOULD NOT APPEAR\n" },
  },
  {
    name: "disabled_skill_is_not_advertised",
    global_files: { "skills/inspect/SKILL.md": instructions.replace("description:", "disable-model-invocation: true\ndescription:") },
  },
];
for (const item of cases) {
  const temp = mkdtempSync(join(tmpdir(), "ahx-pi-skills-"));
  const global = join(temp, "global");
  const workspace = join(temp, "workspace");
  try {
    mkdirSync(workspace, { recursive: true });
    const writeFiles = (base, files) => {
      for (const [name, text] of Object.entries(files ?? {})) {
        const path = join(base, name);
        mkdirSync(dirname(path), { recursive: true });
        writeFileSync(path, text);
      }
    };
    writeFiles(global, item.global_files);
    writeFiles(workspace, item.workspace_files);
    writeFiles(join(workspace, ".ahx"), item.project_files);
    const paths = [join(global, "skills")];
    if (item.trusted) paths.unshift(join(workspace, ".ahx/skills"));
    const { skills } = loadSkills({ cwd: workspace, agentDir: global, skillPaths: paths, includeDefaults: false });
    const tools = createAllToolDefinitions(workspace);
    const selectedTools = item.tools?.split(",") ?? ["read", "bash", "edit", "write"];
    item.model = model;
    item.expected = buildSystemPrompt({
      customPrompt: item.system_prompt,
      selectedTools,
      toolSnippets: Object.fromEntries(selectedTools.map((name) => [name, tools[name].promptSnippet])),
      toolGuidelines: Object.fromEntries(selectedTools.map((name) => [name, tools[name].promptGuidelines])),
      appendSystemPrompt: item.append_system_prompt,
      cwd: workspace, model, skills,
      contextFiles: item.no_context_files ? [] : Object.entries(item.workspace_files ?? {}).filter(([name]) => name === "AGENTS.md").map(([name, content]) => ({ path: join(workspace, name), content })),
    }).replace(/\n\n<docs>[\s\S]*?<\/docs>/, "").replaceAll(global, "<GLOBAL>").replaceAll(workspace, "<WS>");
  } finally {
    rmSync(temp, { recursive: true, force: true });
  }
}
const target = resolve(dirname(fileURLToPath(import.meta.url)), "../crates/ahx-host/tests/fixtures/pi_tools_skills_prompt.json");
writeFileSync(target, `${JSON.stringify({ piVersion: version, cases }, null, 2)}\n`);
console.log(`Generated ${cases.length} complete prompt cases from Pi ${version}`);
