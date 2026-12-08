import { buckets } from "./group.js";
import * as machine_links from "./machine.js";
import {
  highest_status,
  is_collapsed,
  is_pinned,
  last_activity,
  machine_id,
  machine_key,
  machine_ui,
  same_conversation,
  session_ids,
  title,
} from "./model.js";
import { add_tally, empty_tally, tally_is_empty } from "./offscreen.js";
import { describe, merge_summary, workset_key } from "./worksets.js";

export const CONVERSATIONS_KEY = "conversations";

export function session_flip(key) {
  return `session:${machine_id(key.machine)}:${key.id}`;
}

export function project_flip(machine, root) {
  return `project:${machine_id(machine)}:${root}`;
}

export function workset_flip(machine, id) {
  return `workset:${machine_id(machine)}:${id}`;
}

export function bucket_flip(key) {
  return key.machine === undefined
    ? `bucket:${key.bucket}`
    : `bucket:${machine_id(key.machine)}:${key.bucket}`;
}

export function machine_flip(machine) {
  return `machine:${machine_id(machine)}`;
}

export class Sidebar {
  constructor(fields = {}) {
    this.conversations = fields.conversations ?? null;
    this.projects = fields.projects ?? [];
    this.areas = fields.areas ?? [];
    this.by_machine = fields.by_machine ?? false;
    this.machines = fields.machines ?? [];
    this.conversation_ids_by_machine = fields.conversation_ids_by_machine ?? new Map();
    this.grouping = fields.grouping ?? "project";
    this.hide_empty = fields.hide_empty ?? false;
    this.filtering = fields.filtering ?? false;
    this.order = [];
    this.notices = [];
  }

  bucket_of(key) {
    for (const area of this.areas) {
      for (const group of area.buckets) {
        if (group.rows.some((row) => same_conversation(row.key, key))) return group.key;
      }
    }
    return null;
  }

  area_projects(area) {
    return area.projects.map((ix) => this.projects[ix]);
  }

  area_rows(area) {
    if (this.grouping !== "project") return area.buckets.flatMap((group) => group.rows);
    return this.area_projects(area).flatMap((project) => project.items.flatMap(item_rows));
  }

  visible_order() {
    const order = [];
    if (this.conversations && !this.conversations.collapsed) {
      order.push(...this.conversations.rows.map((row) => row.key));
    }
    for (const area of this.areas) {
      if (area.collapsed) continue;
      if (this.grouping !== "project") {
        for (const group of area.buckets) {
          if (!group.collapsed) order.push(...group.rows.map((row) => row.key));
        }
        continue;
      }
      for (const project of this.area_projects(area)) {
        if (project.collapsed) continue;
        for (const item of project.items) {
          if (item.kind === "session") order.push(item.row.key);
          else if (!item.workset.collapsed) order.push(...item.workset.sessions.map((row) => row.key));
        }
      }
    }
    return order;
  }

  flip_order() {
    const order = [];
    if (this.conversations) order.push(...this.conversations.rows.map((row) => session_flip(row.key)));
    for (const area of this.areas) {
      if (area.machine !== undefined) order.push(machine_flip(area.machine));
      if (this.grouping !== "project") {
        for (const group of area.buckets) {
          order.push(bucket_flip(group.key));
          order.push(...group.rows.map((row) => session_flip(row.key)));
        }
        continue;
      }
      for (const project of this.area_projects(area)) {
        order.push(project_flip(project.machine, project.root));
        for (const item of project.items) {
          if (item.kind === "session") {
            order.push(session_flip(item.row.key));
          } else {
            order.push(workset_flip(item.workset.machine, item.workset.id));
            order.push(...item.workset.sessions.map((row) => session_flip(row.key)));
          }
        }
      }
    }
    return order;
  }

  collect_notices() {
    const notices = [];
    const push = (notice) => {
      if (notice) notices.push(notice);
    };
    const each_row = (rows) => rows.forEach((row) => push(row_notice(row)));
    if (this.conversations) {
      if (this.conversations.collapsed) push(folded(CONVERSATIONS_KEY, this.conversations.rows));
      else each_row(this.conversations.rows);
    }
    for (const area of this.areas) {
      if (area.machine !== undefined && area.collapsed) {
        push(folded(machine_flip(area.machine), this.area_rows(area)));
        continue;
      }
      if (this.grouping !== "project") {
        for (const group of area.buckets) {
          if (group.collapsed) push(folded(bucket_flip(group.key), group.rows));
          else each_row(group.rows);
        }
        continue;
      }
      for (const project of this.area_projects(area)) {
        if (project.collapsed) {
          push(folded(project_flip(project.machine, project.root), project.items.flatMap(item_rows)));
          continue;
        }
        for (const item of project.items) {
          if (item.kind === "session") push(row_notice(item.row));
          else if (item.workset.collapsed) {
            push(folded(workset_flip(item.workset.machine, item.workset.id), item.workset.sessions));
          } else each_row(item.workset.sessions);
        }
      }
    }
    return notices;
  }

  notices_besides(selected) {
    const key = selected ? session_flip(selected) : null;
    return this.notices.filter((notice) => notice.key !== key);
  }

  session_rows() {
    return [
      ...(this.conversations?.rows ?? []),
      ...this.areas.flatMap((area) => this.area_rows(area)),
    ];
  }

  has_session(key) {
    return this.session_rows().some((row) => same_conversation(row.key, key));
  }

  running() {
    return new Set(
      this.session_rows()
        .filter((row) => row.status === "running")
        .map((row) => session_flip(row.key)),
    );
  }

  has_remote() {
    return has_remote(this.machines);
  }

  project_keys() {
    return this.projects.map((project) => ({ machine: project.machine, root: project.root }));
  }

  conversation_ids(machine) {
    return this.conversation_ids_by_machine.get(machine_key(machine)) ?? [];
  }

  group_rows(group) {
    if (group.kind === "conversations") return this.conversations?.rows ?? [];
    const project = this.projects.find(
      (candidate) => candidate.machine === group.machine && candidate.root === group.root,
    );
    if (!project) return [];
    return project.items.flatMap((item) => {
      if (item.kind === "session") return group.workset == null ? [item.row] : [];
      return item.workset.id === group.workset ? item.workset.sessions : [];
    });
  }
}

function has_remote(machines) {
  return machines.some((machine) => machine.machine != null);
}

export function item_rows(item) {
  return item.kind === "session" ? [item.row] : item.workset.sessions;
}

export function row_tally(row) {
  if (row.status === "needs_you") return { need: 1, unread: 0 };
  if (row.unread) return { need: 0, unread: 1 };
  return empty_tally();
}

function row_notice(row) {
  const tally = row_tally(row);
  return tally_is_empty(tally) ? null : { key: session_flip(row.key), tally, session: row.key };
}

function folded(key, rows) {
  const tally = empty_tally();
  let first = null;
  for (const row of rows) {
    const own = row_tally(row);
    if (!tally_is_empty(own) && !first) first = row.key;
    add_tally(tally, own);
  }
  return first ? { key, tally, session: first } : null;
}

function unread_ids(attention) {
  return new Set((attention ?? []).filter((session) => session.unread != null).map((session) => session.session_id));
}

export function build_sidebar(input) {
  const { ui, t } = input;
  const pool = input.pool ?? new ValuePool();
  pool.begin();
  const agent_rows = [];
  const projects = [];
  const machines = [];
  const conversation_ids_by_machine = new Map();
  for (const machine of input.machines) {
    const connection = input.connections.remotes.find((remote) => remote.machine === machine.machine);
    const link = machine_links.link(machine, connection, t);
    const data = input.data(machine.machine);
    if (data?.directory) {
      const machine_input = {
        machine: machine.machine,
        style: data.style,
        directory: data.directory,
        states: data.states,
        facts: data.facts,
        agents: input.agent_names.get(machine_key(machine.machine)) ?? new Map(),
        unread: unread_ids(data.attention),
        link,
        remote_name: machine.machine != null ? machine.name : null,
        checks: input.workset_checks,
        t,
        path: input.path,
        pool,
      };
      const ids = fill_machine(machine_input, ui, projects, agent_rows);
      conversation_ids_by_machine.set(machine_key(machine.machine), ids);
    }
    machines.push(
      pool.keep(machine_flip(machine.machine), {
        machine: machine.machine,
        name: machine.name,
        os_icon: machine_links.os_icon(machine.machine, input.connections, input.local_os),
        link,
        received: !!data?.directory,
      }),
    );
  }
  const ordered = pinned_first(
    manual_first(
      projects,
      ui.project_order,
      (project, key) => project.machine === key.machine && project.root === key.root,
    ),
    (project) => project.pinned,
  );
  const by_machine = ui.by_machine && has_remote(machines);
  const filter = input.project_filter;
  const areas = by_machine
    ? machines.map((machine) => area(machine.machine, ordered, ui, filter, input.now, pool))
    : [area(undefined, ordered, ui, filter, input.now, pool)];
  let conversations = null;
  if (agent_rows.length > 0) {
    // 稳定排序：一样新的保留目录里的顺序。
    const rows = pinned_first(
      [...agent_rows].sort((a, b) => b.activity - a.activity),
      (row) => row.pinned,
    );
    conversations = {
      collapsed: is_collapsed(ui, { kind: "conversations" }),
      status: highest_status(rows.map((row) => row.status)),
      rows,
    };
  }
  const sidebar = new Sidebar({
    conversations,
    projects: ordered,
    areas,
    by_machine,
    machines,
    conversation_ids_by_machine,
    grouping: ui.grouping,
    hide_empty: ui.hide_empty_projects,
    filtering: filter.trim() !== "",
  });
  sidebar.order = sidebar.visible_order();
  sidebar.notices = sidebar.collect_notices();
  pool.finish();
  return sidebar;
}

// 内容未变的对象复用上一份引用，供渲染层 memo 按引用跳过重画；返回对象须视为只读。
export class ValuePool {
  constructor() {
    this.previous = new Map();
    this.next = new Map();
  }

  begin() {
    this.next = new Map();
  }

  keep(key, value) {
    const kept = this.previous.get(key)?.find((old) => same_value(old, value)) ?? value;
    const list = this.next.get(key);
    if (list) {
      if (!list.includes(kept)) list.push(kept);
    } else this.next.set(key, [kept]);
    return kept;
  }

  finish() {
    this.previous = this.next;
    this.next = new Map();
  }
}

export function same_value(a, b) {
  if (Object.is(a, b)) return true;
  if (typeof a !== "object" || typeof b !== "object" || a === null || b === null) return false;
  if (Array.isArray(a) !== Array.isArray(b)) return false;
  const keys = Object.keys(a);
  if (keys.length !== Object.keys(b).length) return false;
  return keys.every((key) => Object.hasOwn(b, key) && same_value(a[key], b[key]));
}

function fill_machine(input, ui, projects, agent_rows) {
  const manual_sessions = machine_ui(ui, input.machine)?.conversation_order ?? [];
  const roots = [...input.directory.projects];
  const members = new Map();
  input.directory.conversations.forEach((conversation, ix) => {
    const fact = input.facts[ix];
    if (!fact || fact.id !== conversation.id) return;
    const placement = fact.placement;
    if (placement.kind === "conversations") {
      agent_rows.push(session_row(conversation, fact, input, ui, { kind: "conversations" }, input.remote_name));
    } else if (placement.kind === "project") {
      if (!roots.includes(placement.root)) roots.push(placement.root);
      if (!members.has(placement.root)) members.set(placement.root, []);
      members.get(placement.root).push({ conversation, fact, workset: placement.workset });
    }
  });
  const ids = [];
  for (const root of roots) {
    const group = project_group(root, members.get(root) ?? [], manual_sessions, input, ui);
    for (const item of group.items) ids.push(...item_rows(item).map((row) => row.key.id));
    projects.push(group);
  }
  return ids;
}

function project_group(root, members, manual_sessions, input, ui) {
  const { machine, t, path, style } = input;
  const ordered = manual_first(members, manual_sessions, (member, id) => member.conversation.id === id);
  const rows_of = (workset) =>
    pinned_first(
      ordered
        .filter((member) => (member.workset ?? null) === workset)
        .map((member) =>
          session_row(member.conversation, member.fact, input, ui, {
            kind: "project",
            machine,
            root,
            workset,
          }),
        ),
      (row) => row.pinned,
    );

  const worksets = input.directory.worksets
    .filter((workset) => workset.project_root === root)
    .sort((a, b) => a.position - b.position || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
  const workset_groups = worksets.map((workset) => {
    const sessions = rows_of(workset.id);
    const check = input.checks.get(workset_key(machine, workset.id));
    let merge_lines = [];
    if (check?.last?.result) merge_lines = describe(check.last.result, t);
    else if (check?.last) {
      merge_lines = [t("error.failed", { what: t("action.check_merge"), error: check.last.error })];
    }
    const tooltip = [
      t("workset.tooltip", {
        task: workset.task,
        branch: workset.branch,
        repositories: workset.repositories.map((repository) => repository.name).join(t("list.separator")),
      }),
      ...merge_lines,
    ].join("\n");
    return {
      machine,
      id: workset.id,
      task: workset.task,
      path: path.join(style, path.join(style, workset.project_root, "worktrees"), workset.task),
      tooltip,
      pinned: is_pinned(ui, { kind: "workset", machine, id: workset.id }),
      collapsed: is_collapsed(ui, { kind: "workset", machine, id: workset.id }),
      status: highest_status(sessions.map((row) => row.status)),
      sessions,
      repositories: workset.repositories.map((repository) => ({
        name: repository.name,
        worktree: repository.worktree,
      })),
      merge: merge_summary(check),
      checking: !!check?.running,
    };
  });
  const items = [
    ...workset_groups.filter((workset) => workset.pinned).map((workset) => ({ kind: "workset", workset })),
    ...rows_of(null).map((row) => ({ kind: "session", row })),
    ...workset_groups.filter((workset) => !workset.pinned).map((workset) => ({ kind: "workset", workset })),
  ];
  const status = highest_status(items.flatMap(item_rows).map((row) => row.status));
  let branch = null;
  if (root !== "") {
    const clean_root = path.clean(style, root);
    const state = input.states.find((state) => state.cwd != null && path.clean(style, state.cwd) === clean_root);
    if (state?.branch) branch = state.branch;
  }
  return {
    machine,
    root,
    name: project_name(style, root, path, t),
    machine_name: input.remote_name,
    link: input.link,
    opened: input.directory.projects.includes(root),
    pinned: is_pinned(ui, { kind: "project", machine, root }),
    collapsed: is_collapsed(ui, { kind: "project", machine, root }),
    status,
    branch,
    repositories: input.directory.repositories.filter((repository) => repository.project_root === root).length,
    sessions: members.length,
    items,
  };
}

function session_row(conversation, fact, input, ui, group, machine_name = null) {
  const key = { machine: input.machine, id: conversation.id };
  const states = input.states;
  const activity = last_activity(conversation, states) || Math.max(conversation.last_updated_at ?? 0, 0);
  const status = fact.status;
  const ids = session_ids(conversation);
  let turn_started_at = 0;
  if (status === "running") {
    for (const id of ids) {
      const state = states.find((state) => state.id === id);
      if (state) turn_started_at = Math.max(turn_started_at, state.turn_started_at ?? 0);
    }
  }
  const name = title(fact, !!conversation.acp, input.t);
  const row = {
    key,
    session_id: ids[0] ?? null,
    title: name,
    icon: row_icon(conversation, fact, input.agents),
    status,
    pinned: is_pinned(ui, { kind: "conversation", machine: input.machine, id: conversation.id }),
    activity,
    turn_started_at,
    unread: ids.some((id) => input.unread.has(id)),
    unavailable: input.link.unavailable,
    tooltip: name,
    machine_name,
    group,
    origin: null,
  };
  return input.pool ? input.pool.keep(session_flip(key), row) : row;
}

export function agent_definition(conversation) {
  const acp = conversation.acp;
  if (!acp || acp.automation_id != null) return null;
  const id = (acp.agent_definition_id ?? "").trim();
  return id === "" ? null : id;
}

export function row_icon(conversation, fact, agents) {
  const agent = fact.agent;
  if (conversation.acp) {
    if (!agent) return { kind: "conversation" };
    const definition = agent_definition(conversation);
    let label = agent.label;
    if (definition != null) {
      const named = (agents.get(definition) ?? definition).trim();
      label = `${named === "" ? definition : named} · ${agent.label}`;
    }
    return { kind: "provider", path: agent.icon, label };
  }
  return agent ? { kind: "provider", path: agent.icon, label: agent.label } : { kind: "terminal" };
}

export function area(machine, projects, ui, filter, now, pool = null) {
  const members = [];
  projects.forEach((project, ix) => {
    if (machine !== undefined && project.machine !== machine) return;
    if (!project_matches(project.name, filter)) return;
    members.push(ix);
  });
  const in_area = members.map((ix) => projects[ix]);
  const rows = in_area.flatMap((project) => project.items.flatMap(item_rows));
  return {
    machine,
    collapsed: machine !== undefined && ui.collapsed_machines.has(machine_key(machine)),
    status: highest_status(rows.map((row) => row.status)),
    sessions: rows.length,
    projects: members,
    buckets: bucket_groups(machine, in_area, ui, now, pool),
  };
}

export function bucket_groups(machine, projects, ui, now, pool = null) {
  if (ui.grouping === "project") return [];
  const rows = [];
  for (const project of projects) {
    for (const item of project.items) {
      const workset = item.kind === "workset" ? item.workset : null;
      for (const row of item_rows(item)) {
        const placed = {
          ...row,
          origin: {
            project: project.name,
            branch: project.branch,
            workset: workset ? { task: workset.task, tooltip: workset.tooltip } : null,
          },
          machine_name: machine === undefined ? project.machine_name : row.machine_name,
        };
        rows.push(pool ? pool.keep(session_flip(row.key), placed) : placed);
      }
    }
  }
  return buckets(
    ui.grouping,
    rows.map((row) => [row.status, row.activity]),
    now,
  ).map(([bucket, ixs]) => {
    const members = pinned_first(
      ixs.map((ix) => rows[ix]),
      (row) => row.pinned,
    );
    const key = { machine, bucket };
    return {
      key,
      collapsed: ui.collapsed_buckets.has(bucket_flip(key)),
      status: highest_status(members.map((row) => row.status)),
      rows: members,
    };
  });
}

export function project_matches(name, filter) {
  const query = filter.trim();
  return query === "" || name.toLowerCase().includes(query.toLowerCase());
}

export function project_visible(hide_empty, has_items, pinned, selected) {
  return !hide_empty || has_items || pinned || selected;
}

export function project_name(style, root, path, t) {
  if (root === "") return t("project.no_folder");
  const name = path.file_name(style, root);
  return name ? name : root;
}

export function manual_first(items, manual, is) {
  return items
    .map((item, ix) => {
      const rank = manual.findIndex((m) => is(item, m));
      return { rank: rank < 0 ? Infinity : rank, ix, item };
    })
    .sort((a, b) => a.rank - b.rank || a.ix - b.ix)
    .map(({ item }) => item);
}

export function pinned_first(items, pinned) {
  return [...items.filter((item) => pinned(item)), ...items.filter((item) => !pinned(item))];
}

export function move_near(items, from, to, before, eq = (a, b) => a === b) {
  if (eq(from, to)) return false;
  const from_ix = items.findIndex((item) => eq(item, from));
  if (from_ix < 0) return false;
  const [item] = items.splice(from_ix, 1);
  const to_ix = items.findIndex((candidate) => eq(candidate, to));
  if (to_ix < 0) {
    items.splice(from_ix, 0, item);
    return false;
  }
  const at = before ? to_ix : to_ix + 1;
  items.splice(at, 0, item);
  return at !== from_ix;
}

export function splice_group(all, group) {
  const next = group.filter((id) => all.includes(id))[Symbol.iterator]();
  const out = all.map((id) => {
    if (!group.includes(id)) return id;
    const step = next.next();
    return step.done ? id : step.value;
  });
  out.push(...group.filter((id) => !all.includes(id)));
  return out;
}

// 保留离线或尚未收到目录的机器的项目相对位置，待其连上后恢复。
export function merge_project_order(stored, shown, eq = (a, b) => a === b) {
  const out = [...shown];
  let after = null;
  for (const item of stored) {
    const at = out.findIndex((candidate) => eq(candidate, item));
    if (at >= 0) {
      after = at;
    } else {
      const insert = after === null ? 0 : after + 1;
      out.splice(insert, 0, item);
      after = insert;
    }
  }
  return out;
}

// 切换置顶后移到置顶区边界，避免条目按旧顺序跳到别处难以定位。
export function move_to_pin_boundary(order, item, pinned, eq = (a, b) => a === b) {
  const rest = order.filter((id) => !eq(id, item));
  return [...rest.filter((id) => pinned(id)), item, ...rest.filter((id) => !pinned(id))];
}

// 仅比较共有项先后：增删行有独立的入场/收起动画，不触发 FLIP 重排。
export function reordered(old_order, new_order) {
  const in_old = new Set(old_order);
  const in_new = new Set(new_order);
  const a = old_order.filter((key) => in_new.has(key));
  const b = new_order.filter((key) => in_old.has(key));
  return a.length !== b.length || a.some((key, ix) => key !== b[ix]);
}
