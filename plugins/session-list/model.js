// 会话列表的界面状态（置顶、顺序、折叠、分组）和从工作区目录算东西的纯函数。不 import 宿主
// 模块，用 bun test 就能测。
//
// 权威在哪：
// - 有哪些会话、项目、工作集：那台机器的工作区目录（workspace_directory），运行时是唯一写入方。
//   这里不另存，用的时候现取。会话摆在哪（placement）、状态、名字是能力层算好的派生事实
//   （conversation_facts）。
// - 置顶、手动顺序、折叠、行首头像用哪个：本插件的库（store.js）。SidebarUi 是它的内存缓存，
//   启动时读一次，改的时候同一事件里写库。分组依据、隐藏空项目、按机器分开只在内存里。
// - 选中哪段会话或哪个项目：会话插件（smelt.sessions），这里是它的只读缓存。

export function machine_key(machine) {
  return machine ?? "";
}

export function machine_of_key(key) {
  return key === "" ? null : key;
}

export function machine_id(machine) {
  return machine ?? "@local";
}

export function same_conversation(a, b) {
  return !!a && !!b && a.machine === b.machine && a.id === b.id;
}

export function new_machine_ui() {
  return {
    pinned_conversations: [],
    pinned_projects: [],
    pinned_worksets: new Set(),
    conversation_order: [],
    collapsed_projects: new Set(),
    collapsed_worksets: new Set(),
  };
}

export function new_sidebar_ui() {
  return {
    machines: new Map(),
    project_order: [],
    conversations_collapsed: false,
    grouping: "project",
    hide_empty_projects: false,
    collapsed_buckets: new Set(),
    by_machine: false,
    collapsed_machines: new Set(),
  };
}

export function machine_ui(ui, machine) {
  return ui.machines.get(machine_key(machine));
}

function machine_entry(ui, machine) {
  const key = machine_key(machine);
  let entry = ui.machines.get(key);
  if (!entry) {
    entry = new_machine_ui();
    ui.machines.set(key, entry);
  }
  return entry;
}

export function is_pinned(ui, pin) {
  const entry = machine_ui(ui, pin.machine);
  if (!entry) return false;
  switch (pin.kind) {
    case "conversation":
      return entry.pinned_conversations.includes(pin.id);
    case "project":
      return entry.pinned_projects.includes(pin.root);
    case "workset":
      return entry.pinned_worksets.has(pin.id);
  }
  return false;
}

export function is_collapsed(ui, fold) {
  if (fold.kind === "conversations") return ui.conversations_collapsed;
  const entry = machine_ui(ui, fold.machine);
  if (!entry) return false;
  return fold.kind === "project"
    ? entry.collapsed_projects.has(fold.root)
    : entry.collapsed_worksets.has(fold.id);
}

export function set_pinned(ui, pin, pinned) {
  if (is_pinned(ui, pin) === pinned) return false;
  const entry = machine_entry(ui, pin.machine);
  switch (pin.kind) {
    case "conversation":
      entry.pinned_conversations = toggle_listed(entry.pinned_conversations, pin.id, pinned);
      break;
    case "project":
      entry.pinned_projects = toggle_listed(entry.pinned_projects, pin.root, pinned);
      break;
    case "workset":
      toggle_set(entry.pinned_worksets, pin.id, pinned);
      break;
  }
  return true;
}

export function set_collapsed(ui, fold, collapsed) {
  if (is_collapsed(ui, fold) === collapsed) return false;
  if (fold.kind === "conversations") {
    ui.conversations_collapsed = collapsed;
    return true;
  }
  const entry = machine_entry(ui, fold.machine);
  toggle_set(
    fold.kind === "project" ? entry.collapsed_projects : entry.collapsed_worksets,
    fold.kind === "project" ? fold.root : fold.id,
    collapsed,
  );
  return true;
}

export function set_conversation_order(ui, machine, ids) {
  const entry = machine_entry(ui, machine);
  if (same_list(entry.conversation_order, ids)) return false;
  entry.conversation_order = [...ids];
  return true;
}

export function set_project_order(ui, order) {
  const same =
    ui.project_order.length === order.length &&
    ui.project_order.every((key, ix) => key.machine === order[ix].machine && key.root === order[ix].root);
  if (same) return false;
  ui.project_order = order.map(({ machine, root }) => ({ machine, root }));
  return true;
}

export function prune_ui(ui, machine, known) {
  ui.project_order = ui.project_order.filter(
    (key) => key.machine !== machine || known.roots.has(key.root),
  );
  const entry = machine_ui(ui, machine);
  if (!entry) return;
  entry.pinned_conversations = entry.pinned_conversations.filter((id) => known.conversations.has(id));
  entry.conversation_order = entry.conversation_order.filter((id) => known.conversations.has(id));
  entry.pinned_projects = entry.pinned_projects.filter((root) => known.roots.has(root));
  retain(entry.collapsed_projects, (root) => known.roots.has(root));
  retain(entry.pinned_worksets, (id) => known.worksets.has(id));
  retain(entry.collapsed_worksets, (id) => known.worksets.has(id));
}

// 仅在机器被彻底移除时调用，机器离线时不清理。
export function forget_machine_ui(ui, machine) {
  ui.machines.delete(machine_key(machine));
  ui.project_order = ui.project_order.filter((key) => key.machine !== machine);
  ui.collapsed_machines.delete(machine_key(machine));
  const prefix = `bucket:${machine_id(machine)}:`;
  retain(ui.collapsed_buckets, (key) => !key.startsWith(prefix));
}

function toggle_listed(list, key, on) {
  return on ? [...list, key] : list.filter((item) => item !== key);
}

function toggle_set(set, key, on) {
  if (on) set.add(key);
  else set.delete(key);
}

function retain(set, keep) {
  for (const item of [...set]) if (!keep(item)) set.delete(item);
}

function same_list(a, b) {
  return a.length === b.length && a.every((item, ix) => item === b[ix]);
}

export function folds_over(machine, placement, grouping) {
  switch (placement.kind) {
    case "hidden":
      return [];
    case "conversations":
      return [{ kind: "conversations" }];
    case "project": {
      if (grouping !== "project") return [];
      /** @type {object[]} */
      const folds = [{ kind: "project", machine, root: placement.root }];
      if (placement.workset != null) folds.push({ kind: "workset", machine, id: placement.workset });
      return folds;
    }
  }
  return [];
}

export function show_avatar(choice) {
  return choice?.kind !== "icon";
}

export function same_avatar_choice(a, b) {
  return a.kind === b.kind && (a.kind !== "view" || a.id === b.id);
}

export function session_ids(conversation) {
  const ids = [];
  if (conversation.acp) ids.push(conversation.acp.sid);
  for (const terminal of conversation.terminals ?? []) {
    if (terminal.id != null) ids.push(terminal.id);
  }
  return ids;
}

export function states_in(conversation, states) {
  const ids = session_ids(conversation);
  return states.filter((state) => ids.includes(state.id));
}

// 运行中按回合开始时间而非阶段切换时间，避免并行会话因思考/调工具频繁互换位置。
export function last_activity(conversation, states) {
  let at = 0;
  for (const state of states_in(conversation, states)) {
    at = Math.max(at, state.turn_started_at || state.phase_since || 0);
  }
  return at;
}

export function known_ids(directory, facts) {
  const roots = new Set(directory.projects);
  for (const fact of facts) {
    if (fact.placement.kind === "project") roots.add(fact.placement.root);
  }
  return {
    conversations: new Set(directory.conversations.map((conversation) => conversation.id)),
    roots,
    worksets: new Set(directory.worksets.map((workset) => workset.id)),
  };
}

export function listed_session(machine, session_id, directory, facts) {
  if (!directory) return null;
  const ix = directory.conversations.findIndex((conversation) =>
    session_ids(conversation).includes(session_id),
  );
  if (ix < 0 || facts[ix]?.placement.kind === "hidden") return null;
  return { machine, id: directory.conversations[ix].id };
}

/**
 * @typedef {{ kind: "none" }
 *   | { kind: "session", key: { machine: string | null, id: string } }
 *   | { kind: "project", machine: string | null, root: string }} Selection
 */

/** @returns {Selection} */
export function selection_from_wire(selected) {
  switch (selected?.kind) {
    case "conversation":
      return { kind: "session", key: { machine: selected.machine ?? null, id: selected.conversation_id } };
    case "project":
      return { kind: "project", machine: selected.machine ?? null, root: selected.root };
    default:
      return { kind: "none" };
  }
}

export function selected_session(selection) {
  return selection.kind === "session" ? selection.key : null;
}

export function title(fact, has_acp, t) {
  return fact.name ?? (has_acp ? t("kind.conversation") : t("kind.terminal"));
}

const RANK = { needs_you: 0, running: 1, idle: 2 };

export function highest_status(statuses) {
  let best = "idle";
  for (const status of statuses) if (RANK[status] < RANK[best]) best = status;
  return best;
}
