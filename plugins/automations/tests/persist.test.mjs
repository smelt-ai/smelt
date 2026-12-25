// 编辑器保存编排（plugins/automations/nsh/state.ts）：保存请求在途时继续编辑，最新草稿必须落盘，
// runOnceFromEditor 要等最新草稿落盘后再运行一次。宿主模块（"nsh"、"smelt/sdk"）在这里用假的顶替，
// 只提供保存流程经过的那几样。
import { afterEach, expect, mock, test } from "bun:test";

function fakeSignal(initial) {
  let value = initial;
  const read = () => value;
  read.set = (next) => {
    value = next;
  };
  read.update = (fn) => {
    value = fn(value);
  };
  return read;
}

let state = null;
let listeners = [];
let bootTasks = [];
let sid = 0;
let loads = 0;
let onRequest = async () => null;

const store = {
  migrate: async () => {},
  query: async () => [],
  execute: async () => {},
};

const sdk = {
  agentCatalog: () => ({ conversation_agents: [] }),
  agentConversationReady: (agent) => Boolean(agent?.ready),
  automationScheduleProblem: () => null,
  automationTriggerProblem: () => null,
  bootTask: (work) => {
    const task = Promise.resolve(typeof work === "function" ? work() : work);
    bootTasks.push(task);
    return task;
  },
  call: async () => null,
  clipboardWrite: async () => {},
  command: () => null,
  hostReady: () => true,
  initHost: async () => ({}),
  machineMeta: () => [{ machine: null, name: "local", unavailable: null }],
  machineMetaEntry: (machine) => ({ machine: machine ?? null, name: "local", unavailable: null }),
  newSessionId: () => `sid-${++sid}`,
  onEvent: (handler) => {
    listeners.push(handler);
    return () => {};
  },
  onSlices: () => () => {},
  registerTopics: async () => {},
  registerViews: async () => {},
  request: (machine, req) => onRequest(machine, req),
  run: async () => null,
  sessionStates: () => [],
  stableMemo: (fn) => fn,
  store,
  t: (key) => key,
  currentTheme: null,
  text: (key) => ({ en: key }),
  views: () => [],
};

mock.module("nsh", () => ({ signal: fakeSignal }));
mock.module("smelt/sdk", () => sdk);

/** 每个用例一份新的 state 模块，互不带走在途保存。 */
async function boot() {
  listeners = [];
  bootTasks = [];
  sid = 0;
  onRequest = async () => null;
  loads += 1;
  state = await import(`../nsh/state.ts?case=${loads}`);
  await state.bootAutomations();
  await Promise.allSettled(bootTasks);
  return state;
}

afterEach(() => {
  state?.closeEditor();
  state = null;
  onRequest = async () => null;
});

const STORE_ID = "store-1";
const EXISTING = {
  id: "auto-1",
  name: "日报",
  enabled: true,
  trigger: { schedules: [], webhooks: [{ endpoint: "tok-1", secret: "tok-1" }], events: [] },
  action: { type: "shell", command: "echo v1" },
  sinks: [{ type: "local" }],
};

function snapshot(automations) {
  return {
    schema_version: 2,
    store_id: STORE_ID,
    revision: 1,
    timezone_fingerprint: "",
    automations,
    states: [],
    runs: [],
    store_error: null,
    webhook_base_url: null,
  };
}

function pushSnapshot(automations) {
  for (const listener of listeners) {
    listener({
      type: "runtime_topic",
      topic: "automations.changed",
      machine: null,
      message: { kind: "snapshot", payload: { revision: 1, data: snapshot(automations) } },
    });
  }
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const tick = () => new Promise((resolve) => setTimeout(resolve, 0));

/** 等结果；超时说明保存互相等待、永远不结束。 */
function settleWithin(promise, ms = 500) {
  return Promise.race([
    promise,
    new Promise((resolve) => setTimeout(() => resolve("timeout"), ms)),
  ]);
}

test("已有自动化：保存期间继续编辑，重试把最新草稿落盘", async () => {
  const state = await boot();
  pushSnapshot([EXISTING]);
  state.openAutomationEditor({ machine: null, id: "auto-1" });
  expect(state.editor()?.isNew).toBe(false);

  state.setEditorCommand("echo v2");
  const firstUpsert = deferred();
  const upserts = [];
  onRequest = (machine, req) => {
    if (req.op === "automation_command" && req.command.command === "upsert") {
      upserts.push(req.command.automation);
      return upserts.length === 1
        ? firstUpsert.promise
        : Promise.resolve({ automations: snapshot([]) });
    }
    return Promise.resolve(null);
  };

  const save = state.persistEditor({ action: "autosave" });
  await tick();
  expect(upserts.length).toBe(1);
  expect(upserts[0].action.command).toBe("echo v2");

  state.setEditorCommand("echo v3");
  firstUpsert.resolve({ automations: snapshot([]) });

  expect(await settleWithin(save)).toBe(true);
  expect(upserts.length).toBe(2);
  expect(upserts[1].action.command).toBe("echo v3");
  const ed = state.editor();
  expect(ed.savedRevision).toBe(ed.draftRevision);
  expect(ed.savingRevision).toBe(null);
});

test("新建自动化：创建在途时继续编辑，最新内容也落盘", async () => {
  const state = await boot();
  state.addAutomation(null);
  expect(state.editor()?.isNew).toBe(true);
  state.setEditorName("新自动化");
  state.addEditorTriggerPreset("webhook");
  state.setEditorCommand("echo first");

  const firstUpsert = deferred();
  const upserts = [];
  onRequest = (machine, req) => {
    if (req.op === "automation_command" && req.command.command === "upsert") {
      upserts.push(req.command.automation);
      return upserts.length === 1
        ? firstUpsert.promise
        : Promise.resolve({ automations: snapshot([]) });
    }
    return Promise.resolve(null);
  };

  const save = state.persistEditor({ action: "create" });
  await tick();
  expect(upserts.length).toBe(1);
  expect(upserts[0].name).toBe("新自动化");
  expect(upserts[0].action.command).toBe("echo first");

  state.setEditorCommand("echo latest");
  firstUpsert.resolve({ automations: snapshot([]) });

  expect(await settleWithin(save)).toBe(true);
  expect(upserts.length).toBe(2);
  expect(upserts[1].action.command).toBe("echo latest");
  const ed = state.editor();
  expect(ed.isNew).toBe(false);
  expect(ed.savedRevision).toBe(ed.draftRevision);
});

test("运行一次：等在途保存与之后的最新草稿都落盘再运行", async () => {
  const state = await boot();
  pushSnapshot([EXISTING]);
  state.openAutomationEditor({ machine: null, id: "auto-1" });
  state.setEditorCommand("echo v2");

  const firstUpsert = deferred();
  const upserts = [];
  const runOnces = [];
  onRequest = (machine, req) => {
    if (req.op === "automation_command") {
      if (req.command.command === "upsert") {
        upserts.push(req.command.automation);
        return upserts.length === 1
          ? firstUpsert.promise
          : Promise.resolve({ automations: snapshot([]) });
      }
      if (req.command.command === "run_once") {
        runOnces.push(req.command);
        return Promise.resolve({});
      }
    }
    return Promise.resolve(null);
  };

  const save = state.persistEditor({ action: "autosave" });
  await tick();
  expect(upserts.length).toBe(1);

  state.setEditorCommand("echo v3");
  const run = state.runOnceFromEditor();
  await tick();
  expect(runOnces.length).toBe(0);

  firstUpsert.resolve({ automations: snapshot([]) });
  expect(await settleWithin(run)).not.toBe("timeout");
  expect(await settleWithin(save)).toBe(true);
  expect(upserts.length).toBe(2);
  expect(upserts[1].action.command).toBe("echo v3");
  expect(runOnces.length).toBe(1);
  expect(runOnces[0].automation_id).toBe("auto-1");
  expect(state.editor()?.runningOnce).toBe(false);
});

test("排队的保存被跳过时不顶掉在途保存，运行一次仍等到最新草稿再运行", async () => {
  const state = await boot();
  pushSnapshot([EXISTING]);
  state.openAutomationEditor({ machine: null, id: "auto-1" });
  state.setEditorCommand("echo v2");

  const gates = [deferred(), deferred(), deferred(), deferred()];
  const upserts = [];
  const runOnces = [];
  onRequest = (machine, req) => {
    if (req.op === "automation_command") {
      if (req.command.command === "upsert") {
        upserts.push(req.command.automation);
        return gates[upserts.length - 1].promise;
      }
      if (req.command.command === "run_once") {
        runOnces.push(req.command);
        return Promise.resolve({});
      }
    }
    return Promise.resolve(null);
  };

  const saveA = state.persistEditor({ action: "autosave" });
  await tick();
  expect(upserts.length).toBe(1);

  // 保存 A 在途时又来了两个保存调用，都在等 A。
  const saveB = state.persistEditor({ action: "regen" });
  const saveC = state.persistEditor({ action: "autosave" });
  state.setEditorCommand("echo v3");
  gates[0].resolve({ automations: snapshot([]) });
  await tick();
  expect(upserts.length).toBe(2);
  gates[1].resolve({ automations: snapshot([]) });
  expect(await settleWithin(saveA)).toBe(true);
  await tick();

  // B 接手保存 echo v3（第三个 upsert 在途）；C 这时看到 savingRevision 非空，跳过且不能清掉 B 的登记。
  expect(upserts.length).toBe(3);
  expect(await settleWithin(saveC)).toBe(false);

  state.setEditorCommand("echo v4");
  const run = state.runOnceFromEditor();
  await tick();
  expect(runOnces.length).toBe(0);

  gates[2].resolve({ automations: snapshot([]) });
  await tick();
  gates[3].resolve({ automations: snapshot([]) });
  expect(await settleWithin(saveB)).toBe(true);
  expect(await settleWithin(run)).not.toBe("timeout");

  expect(upserts.length).toBe(4);
  expect(upserts[3].action.command).toBe("echo v4");
  const ed = state.editor();
  expect(ed.savedRevision).toBe(ed.draftRevision);
  expect(runOnces.length).toBe(1);
  expect(runOnces[0].automation_id).toBe("auto-1");
  expect(ed.runningOnce).toBe(false);
});
