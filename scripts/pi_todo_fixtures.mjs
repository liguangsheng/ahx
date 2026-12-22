// 驱动原扩展生成 todo 对照样本：
//   node scripts/pi_todo_fixtures.mjs <@pi9/todo 目录> <Pi 的 node_modules 目录>
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

if (!process.argv[3]) throw new Error("Expected the @pi9/todo and Pi node_modules paths");
const root = resolve(process.argv[2]);
const pi = join(resolve(process.argv[3]), "@earendil-works");
const { createJiti } = createRequire(join(root, "package.json"))("jiti");
// 同 Pi 的扩展加载器：这几个包解析到 Pi 自己的那一份。
const jiti = createJiti(join(root, "src/"), {
  alias: {
    typebox: createRequire(join(pi, "pi-coding-agent/package.json")).resolve("typebox"),
    "@earendil-works/pi-tui": join(pi, "pi-tui/dist/index.js"),
    "@earendil-works/pi-coding-agent": join(pi, "pi-coding-agent/dist/index.js"),
  },
});
const { registerTodoTool } = await jiti.import(join(root, "src/tool.ts"));

// ahx 每轮最多提醒 5 次，其余阈值用扩展的默认值。
const agentDir = mkdtempSync(join(tmpdir(), "ahx-pi-todo-"));
process.env.PI_CODING_AGENT_DIR = agentDir;
mkdirSync(join(agentDir, "todo"));
writeFileSync(join(agentDir, "todo/settings.json"), JSON.stringify({ reminderMaxPerRun: 5 }));

async function start() {
  const handlers = {};
  let tool;
  registerTodoTool({ on: (name, handler) => { handlers[name] = handler; }, registerTool: (value) => { tool = value; } });
  const ctx = {
    cwd: agentDir, hasUI: false, isProjectTrusted: () => false, isIdle: () => true,
    ui: { notify: (text) => { throw new Error(text); } }, sessionManager: { getBranch: () => [] },
  };
  await handlers.session_start({}, ctx);
  return { handlers, tool, ctx };
}

const task = (name, description = `${name} in detail`) => ({ name, description });
const phase = (name, ...tasks) => ({ name, tasks: tasks.map((item) => typeof item === "string" ? task(item) : item) });
const set = (...phases) => ({ action: "set", phases });
const add = (...phases) => ({ action: "add", phases });
const move = (workingOn, ...changes) => ({
  action: "transition",
  transitions: changes.map(([name, item, status]) => ({ phase: name, task: item, status })),
  ...(workingOn === undefined ? {} : { workingOn }),
});
const view = { action: "view" };
const plan = set(phase("Build", "Write state", "Write tool", "Wire host"), phase("文档", "更新 README"));

const calls = {
  lifecycle: [
    view, plan, view,
    move("Writing the state module", ["Build", "Write state", "in_progress"]),
    move("Writing the tool", ["Build", "Write state", "completed"], ["Build", "Write tool", "in_progress"]),
    add(phase("Build", "Fix lint"), phase("Release", "Tag version")),
    move(undefined, ["Build", "Write tool", "completed"], ["Build", "Wire host", "cancelled"]),
    move("改写文档", ["Build", "Fix lint", "cancelled"], ["文档", "更新 README", "in_progress"]),
    move(undefined, ["文档", "更新 README", "completed"], ["Release", "Tag version", "completed"]),
    view,
    set(phase("Next", "Start over")),
  ],
  rejected_transitions: [
    move("x", ["Build", "Write state", "in_progress"]),
    plan,
    move(undefined, ["Build", "Write state", "in_progress"]),
    move("x", ["Nope", "Write state", "in_progress"]),
    move("x", ["Build", "Nope", "in_progress"]),
    move("x", ["Build", "Write state", "in_progress"], ["Build", "Write state", "completed"]),
    move("x", ["Build", "Write state", "in_progress"], ["文档", "更新 README", "in_progress"]),
    { action: "transition", transitions: [], workingOn: "x" },
    { action: "transition", workingOn: "x" },
    { action: "transition", transitions: [{ phase: "Build", task: "Write state", status: "done" }] },
    { action: "transition", transitions: [{ phase: "Build", task: "Write state" }] },
    { action: "transition", transitions: [{ phase: "Build", task: "Write state", status: "pending", note: "x" }] },
    move(" padded ", ["Build", "Write state", "in_progress"]),
    move("", ["Build", "Write state", "in_progress"]),
    { ...move(undefined, ["Build", "Write state", "pending"]), workingOn: null },
    { ...move(undefined, ["Build", "Write state", "pending"]), phases: [] },
    view,
  ],
  rejected_plans: [
    {}, { action: "remove" }, { action: "set" }, { action: "set", phases: [] }, { action: "set", phases: {} },
    { action: "set", phases: ["x"] }, { action: "set", phases: [{ name: "A" }] },
    { action: "set", phases: [{ name: "A", tasks: [] }] }, { action: "set", phases: [{ name: "A", tasks: [1] }] },
    { action: "set", phases: [{ name: "A", tasks: [{ name: "one" }] }] },
    { action: "set", phases: [{ name: "", tasks: [task("one")] }] },
    { action: "set", phases: [{ name: " A", tasks: [task("one")] }] },
    { action: "set", phases: [{ name: "A", tasks: [task("\u00a0one")] }] },
    { action: "set", phases: [{ name: "A", tasks: [{ ...task("one"), status: "pending" }] }] },
    { action: "set", phases: [{ name: "A", tasks: [task("one")], note: "x" }] },
    { ...set(phase("A", "one")), workingOn: "x" }, { action: "view", phases: [] },
    set(phase("A", "one", "one")), set(phase("A", "one"), phase("A", "two")),
    set(phase("A", "one"), phase("B", "one")),
    add(phase("A", "one")), add(phase("A", "two"), phase("A", "three")), add(phase("C", "one")),
  ],
};

async function replay(inputs) {
  const { tool, ctx } = await start();
  const results = [];
  for (const input of inputs) {
    try {
      const { content, details } = await tool.execute("call", structuredClone(input), undefined, undefined, ctx);
      results.push({ input, text: content[0].text, details });
    } catch (error) {
      results.push({ input, error: error.message });
    }
  }
  return results;
}

// 每一轮是若干次请求；calls 是这次请求的回复里调用的 todo，compact 表示回复之后发生压缩。
const quiet = (count, output = 100) => Array.from({ length: count }, () => ({ output }));
const begin = { output: 100, calls: [plan, move("Writing the state module", ["Build", "Write state", "in_progress"])] };
const finish = {
  output: 100,
  calls: [move(undefined, ...["Write state", "Write tool", "Wire host"].map((name) => ["Build", name, "completed"]), ["文档", "更新 README", "cancelled"])],
};
const runs = {
  no_plan: [quiet(12)],
  by_turns_and_capped_per_run: [[begin, ...quiet(52)], quiet(10)],
  by_output: [[begin, ...quiet(3, 9000), ...quiet(12, 4000)]],
  interaction_resets: [[begin, ...quiet(6), { output: 100, calls: [view] }, ...quiet(9)]],
  compaction_supplies_the_plan: [[begin, ...quiet(6), { output: 100, compact: true }, ...quiet(9)]],
  finished_plan: [[begin, finish, ...quiet(9), { output: 100, compact: true }, ...quiet(2)]],
};

async function remind(turns) {
  const { handlers, tool, ctx } = await start();
  const result = [];
  for (const run of turns) {
    handlers.before_agent_start({}, ctx);
    const requests = [];
    for (const turn of run) {
      const messages = handlers.context({ messages: [] }, ctx)?.messages ?? [];
      if (messages.length > 1) throw new Error("expected at most one reminder");
      requests.push({ ...turn, reminder: messages[0]?.content ?? null });
      for (const input of turn.calls ?? []) await tool.execute("call", structuredClone(input), undefined, undefined, ctx);
      handlers.turn_end({ message: { role: "assistant", usage: { output: turn.output } } }, ctx);
      if (turn.compact) handlers.session_compact({}, ctx);
    }
    result.push(requests);
  }
  return result;
}

const map = async (object, transform) =>
  Object.fromEntries(await Promise.all(Object.entries(object).map(async ([key, value]) => [key, await transform(value)])));
try {
  const { tool } = await start();
  const { name, description, promptSnippet, promptGuidelines, parameters } = tool;
  const fixture = {
    source: `@pi9/todo ${JSON.parse(readFileSync(join(root, "package.json"), "utf8")).version}`,
    definition: { name, description, promptSnippet, promptGuidelines, parameters },
    calls: await map(calls, replay),
    reminders: await map(runs, remind),
  };
  const output = join(dirname(fileURLToPath(import.meta.url)), "../plugins/ahx-todo/tests/fixtures/pi_todo.json");
  writeFileSync(output, `${JSON.stringify(fixture, null, 1)}\n`);
} finally {
  rmSync(agentDir, { recursive: true, force: true });
}
