import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "bun:test";

import { ListStore } from "../store.js";
import { open_db } from "./sqlite.mjs";

async function store() {
  const dir = mkdtempSync(join(tmpdir(), "session-list-"));
  const list = new ListStore(open_db(join(dir, "store.sqlite3")));
  await list.open();
  expect(list.ready).toBeTruthy();
  return list;
}

const conversation = (machine, id) => ({ kind: "conversation", machine, id });

test("置顶按先后、分机器记", async () => {
  const list = await store();
  list.set_pinned(conversation(null, "b"), true);
  list.set_pinned(conversation(null, "a"), true);
  list.set_pinned(conversation("box", "c"), true);
  // 再置顶一次不改位置。
  list.set_pinned(conversation(null, "b"), true);
  list.set_pinned({ kind: "project", machine: null, root: "/repo" }, true);
  list.set_pinned({ kind: "workset", machine: "box", id: "w" }, true);
  await list.flush();
  let ui = await list.read_sidebar();
  expect(ui.machines.get("").pinned_conversations).toStrictEqual(["b", "a"]);
  expect(ui.machines.get("box").pinned_conversations).toStrictEqual(["c"]);
  expect(ui.machines.get("").pinned_projects).toStrictEqual(["/repo"]);
  expect(ui.machines.get("box").pinned_worksets.has("w")).toBeTruthy();
  list.set_pinned(conversation(null, "b"), false);
  await list.flush();
  ui = await list.read_sidebar();
  expect(ui.machines.get("").pinned_conversations).toStrictEqual(["a"]);
});

test("顺序整份换，折叠来回切", async () => {
  const list = await store();
  const project = (machine, root) => ({ machine, root });
  list.set_project_order([project(null, "/b"), project(null, "/a")]);
  list.set_project_order([project(null, "/a"), project("box", "/r"), project(null, "/c")]);
  list.set_conversation_order("box", ["x", "y"]);
  list.set_collapsed({ kind: "project", machine: null, root: "/a" }, true);
  list.set_collapsed({ kind: "workset", machine: "box", id: "w" }, true);
  list.set_collapsed({ kind: "conversations" }, true);
  await list.flush();
  let ui = await list.read_sidebar();
  // 整份换掉，跨机器的先后照存。
  expect(ui.project_order).toStrictEqual([project(null, "/a"), project("box", "/r"), project(null, "/c")]);
  expect(ui.machines.get("").collapsed_projects.has("/a")).toBeTruthy();
  expect(ui.machines.get("box").conversation_order).toStrictEqual(["x", "y"]);
  expect(ui.machines.get("box").collapsed_worksets.has("w")).toBeTruthy();
  expect(ui.conversations_collapsed).toBeTruthy();

  list.set_collapsed({ kind: "conversations" }, false);
  list.set_collapsed({ kind: "project", machine: null, root: "/a" }, false);
  await list.flush();
  ui = await list.read_sidebar();
  expect(ui.conversations_collapsed).toBeFalsy();
  // 本机什么都不剩时不留这一项。
  expect(!ui.machines.has("") || ui.machines.get("").collapsed_projects.size === 0).toBeTruthy();
});

test("行首头像的选择存得回来", async () => {
  const list = await store();
  expect(await list.avatar_choice()).toStrictEqual({ kind: "unset" });
  for (const choice of [
    { kind: "view", id: "someone.avatars/avatar" },
    { kind: "icon" },
    { kind: "view", id: "other.avatars/avatar" },
    { kind: "unset" },
  ]) {
    list.save_avatar_choice(choice);
    await list.flush();
    expect(await list.avatar_choice()).toStrictEqual(choice);
  }
});

test("清掉目录里已经没有的", async () => {
  const list = await store();
  for (const id of ["keep", "gone"]) list.set_pinned(conversation(null, id), true);
  list.set_conversation_order(null, ["gone", "keep"]);
  list.set_pinned(conversation("box", "gone"), true);
  list.set_collapsed({ kind: "project", machine: null, root: "/old" }, true);
  list.set_collapsed({ kind: "workset", machine: null, id: "w-old" }, true);
  list.prune(null, { conversations: new Set(["keep"]), roots: new Set(), worksets: new Set() });
  await list.flush();
  let ui = await list.read_sidebar();
  const local = ui.machines.get("");
  expect(local.pinned_conversations).toStrictEqual(["keep"]);
  expect(local.conversation_order).toStrictEqual(["keep"]);
  expect(local.collapsed_projects.size).toBe(0);
  expect(local.collapsed_worksets.size).toBe(0);
  // 别的机器不受影响。
  expect(ui.machines.get("box").pinned_conversations).toStrictEqual(["gone"]);

  list.forget_machine("box");
  await list.flush();
  ui = await list.read_sidebar();
  expect(ui.machines.has("box")).toBeFalsy();
});

test("库比插件新：不记，只在内存里用", async () => {
  const dir = mkdtempSync(join(tmpdir(), "session-list-"));
  const db = open_db(join(dir, "store.sqlite3"));
  db.raw.exec("PRAGMA user_version = 9");
  const list = new ListStore(db);
  const error = console.error;
  console.error = () => {};
  try {
    await list.open();
  } finally {
    console.error = error;
  }
  expect(list.ready).toBeFalsy();
  list.set_pinned(conversation(null, "a"), true);
  expect((await list.read_sidebar()).machines.size).toBe(0);
});
