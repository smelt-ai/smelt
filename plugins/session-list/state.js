import * as peers from "./peers.js";
import { LIST } from "./contract.js";
import {
  folds_over,
  forget_machine_ui,
  known_ids,
  listed_session,
  machine_key,
  prune_ui,
  same_avatar_choice,
  same_conversation,
  selection_from_wire,
  selected_session,
  session_ids,
  set_collapsed,
  set_conversation_order,
  set_pinned,
  set_project_order,
} from "./model.js";
import { initial_location, NewSession } from "./new_session.js";
import { Repositories } from "./repositories.js";
import { bucket_flip, build_sidebar, project_flip, session_flip, Sidebar, ValuePool, workset_flip } from "./sidebar.js";
import { due_checks, WORKSET_GIT_TIMEOUT, workset_key } from "./worksets.js";
import { message } from "./util.js";

export const NEW_SESSION_CATALOG_TOPIC = "new_session.catalog_changed";

export function fail_key(target) {
  switch (target.kind) {
    case "conversation":
      return session_flip(target.key);
    case "project":
      return project_flip(target.machine, target.root);
    case "workset":
      return workset_flip(target.machine, target.id);
  }
  throw new Error(`不认识的行：${target.kind}`);
}

export class SessionList {
  constructor(host, store, ui, avatar) {
    this.host = host;
    this.store = store;
    this.ui = ui;
    /** @type {import("./model.js").Selection} */
    this.selection = { kind: "none" };
    this.fresh = null;
    this.located = null;
    this.sidebar = new Sidebar();
    this.sidebar_pool = new ValuePool();
    this.agent_names = new Map();
    this.agent_settings = new Map();
    this.agent_settings_failure = null;
    this.launchers = new Set();
    this.palette = null;
    this.repositories = null;
    // 刚收起的输入框可能还会被下一帧绘制引用，延后到下次建输入框前再释放。
    this.retired_inputs = [];
    this.known_machines = new Set();
    this.seen = new Map();
    // 防止启动时的异步查询晚返回覆盖已收到的 selection-changed 事件。
    this.heard_selection = false;
    this.workset_checks = new Map();
    this.avatar = avatar;
    this.project_filter = "";
    this.failures = new Map();
    this.catalogs = new Map();
  }

  loaded(ui, avatar) {
    this.ui = ui;
    this.avatar = avatar;
    this.fetched_selection = false;
    this.fetched_agent_settings = false;
    this.rebuild();
  }

  has_peer_command(id) {
    return typeof this.host.command !== "function" || this.host.command(id) != null;
  }

  sync_peer_commands() {
    const host = this.host;
    const tasks = [];
    if (!this.heard_selection && !this.fetched_selection && this.has_peer_command(peers.SELECTION)) {
      this.fetched_selection = true;
      tasks.push(
        host
          .run(peers.SELECTION)
          .then((selected) => {
            if (!this.heard_selection) this.on_selection(selected);
          })
          .catch((error) => {
            this.fetched_selection = false;
            console.error(`[session-list] 问会话插件选中了什么失败：${message(error)}`);
          }),
      );
    }
    if (!this.fetched_agent_settings && this.has_peer_command(peers.AGENT_SETTINGS)) {
      this.fetched_agent_settings = true;
      tasks.push(
        this.read_agent_settings().catch((error) => {
          this.fetched_agent_settings = false;
          this.notify_error(this.failed(host.t("action.read_agent_settings"), message(error)));
        }),
      );
    }
    return Promise.all(tasks);
  }

  async start() {
    const host = this.host;
    this.known_machines = new Set(host.machines().map((machine) => machine_key(machine.machine)));
    this.on_sessions_changed();
    this.refresh_worksets(false);
    await this.sync_peer_commands();
  }

  rebuild() {
    const host = this.host;
    this.sidebar = build_sidebar({
      machines: host.machines(),
      connections: host.connections(),
      local_os: host.local_os,
      data: (machine) => {
        const directory = host.workspace_directory(machine);
        if (!directory) return null;
        return {
          style: host.path_style(machine),
          directory,
          states: host.session_states(machine),
          facts: host.conversation_facts(machine),
          attention: host.session_attention(machine),
        };
      },
      agent_names: this.agent_names,
      workset_checks: this.workset_checks,
      ui: this.ui,
      project_filter: this.project_filter,
      now: host.now(),
      t: host.t,
      path: host.path,
      pool: this.sidebar_pool,
    });
    host.redraw();
  }

  set_failure(target, failure) {
    const key = fail_key(target);
    const before = this.failures.get(key);
    if (!failure) {
      if (!before) return;
      this.failures.delete(key);
    } else {
      if (before && before.what === failure.what && before.error === failure.error) return;
      this.failures.set(key, failure);
    }
    this.host.redraw();
  }

  set_avatar(choice) {
    if (same_avatar_choice(this.avatar, choice)) return;
    this.store.save_avatar_choice(choice);
    this.avatar = choice;
    this.host.redraw();
  }

  set_pinned(pin, pinned) {
    if (!set_pinned(this.ui, pin, pinned)) return;
    this.store.set_pinned(pin, pinned);
    this.rebuild();
  }

  set_collapsed(fold, collapsed) {
    if (!set_collapsed(this.ui, fold, collapsed)) return;
    this.store.set_collapsed(fold, collapsed);
    this.rebuild();
  }

  set_project_order(order) {
    if (!set_project_order(this.ui, order)) return;
    this.store.set_project_order(order);
    this.rebuild();
  }

  set_conversation_order(machine, ids) {
    if (!set_conversation_order(this.ui, machine, ids)) return;
    this.store.set_conversation_order(machine, ids);
    this.rebuild();
  }

  // TODO(待确认表结构)：分组依据、隐藏空项目尚未入库，重启恢复默认。
  set_grouping(grouping) {
    if (this.ui.grouping === grouping) return;
    this.ui.grouping = grouping;
    this.rebuild();
  }

  set_hide_empty_projects(hide) {
    if (this.ui.hide_empty_projects === hide) return;
    this.ui.hide_empty_projects = hide;
    this.rebuild();
  }

  set_project_filter(query) {
    if (this.project_filter === query) return;
    this.project_filter = query;
    this.rebuild();
  }

  reveal(key) {
    const host = this.host;
    const directory = host.workspace_directory(key.machine);
    if (!directory) return;
    const ix = directory.conversations.findIndex((conversation) => conversation.id === key.id);
    if (ix < 0) return;
    const at = host.conversation_facts(key.machine)[ix]?.placement;
    if (!at) return;
    let changed = false;
    if (this.project_filter !== "" && !this.sidebar.has_session(key)) {
      this.project_filter = "";
      changed = true;
    }
    for (const fold of folds_over(key.machine, at, this.ui.grouping)) {
      if (set_collapsed(this.ui, fold, false)) {
        this.store.set_collapsed(fold, false);
        changed = true;
      }
    }
    if (changed) this.rebuild();
    if (this.ui.by_machine) this.set_machine_collapsed(key.machine, false);
    const bucket = this.sidebar.bucket_of(key);
    if (bucket != null) this.set_bucket_collapsed(bucket_flip(bucket), false);
  }

  set_bucket_collapsed(bucket, collapsed) {
    if (toggle(this.ui.collapsed_buckets, bucket, collapsed)) this.rebuild();
  }

  set_by_machine(by_machine) {
    if (this.ui.by_machine === by_machine) return;
    this.ui.by_machine = by_machine;
    this.rebuild();
  }

  set_machine_collapsed(machine, collapsed) {
    if (toggle(this.ui.collapsed_machines, machine_key(machine), collapsed)) this.rebuild();
  }

  on_event(event) {
    for (const launcher of this.launchers) launcher.on_event(event);
    switch (event.type) {
      case "sessions_changed":
        this.on_sessions_changed();
        this.refresh_worksets(false);
        return;
      case "window_activated":
        this.refresh_worksets(true);
        return;
      case "machines_changed":
        this.on_machines_changed();
        return;
      case "locale_changed":
        this.rebuild();
        return;
      case "views_changed":
      case "context_menu_items_changed":
        this.host.redraw();
        return;
      case "commands_changed":
        void this.sync_peer_commands();
        return;
      case "runtime_topic":
        if (event.topic === NEW_SESSION_CATALOG_TOPIC) {
          this.on_catalog_topic(event.machine, event.message);
        }
        return;
      case "open_paths":
        this.open_paths(event.machine, event.paths);
        return;
      case "plugin":
        if (event.name === peers.SELECTION_CHANGED) {
          this.heard_selection = true;
          this.on_selection(event.payload);
        } else if (event.name === peers.CONVERSATION_CREATED) {
          this.on_created(event.payload);
        } else if (event.name === peers.AGENT_SETTINGS_CHANGED) {
          this.on_agent_settings(event.payload);
        }
        return;
    }
  }

  on_sessions_changed() {
    const host = this.host;
    for (const { machine } of host.machines()) {
      const directory = host.workspace_directory(machine);
      if (!directory) continue;
      const version = `${directory.epoch}\u0000${directory.revision}`;
      const key = machine_key(machine);
      if (this.seen.get(key) === version) continue;
      const known = known_ids(directory, host.conversation_facts(machine));
      prune_ui(this.ui, machine, known);
      this.store.prune(machine, known);
      this.seen.set(key, version);
    }
    this.rebuild();
  }

  cached_catalog(machine) {
    return this.catalogs.get(machine_key(machine)) ?? null;
  }

  cache_catalog(machine, catalog) {
    if (!catalog || typeof catalog !== "object" || !catalog.sections) return;
    this.catalogs.set(machine_key(machine), { catalog, fetchedAt: Date.now() });
  }

  apply_catalog(machine, catalog) {
    if (!catalog || typeof catalog !== "object" || !catalog.sections) return;
    this.cache_catalog(machine, catalog);
    const key = machine_key(machine);
    for (const launcher of this.launchers) {
      if (machine_key(launcher.machine) === key && typeof launcher.on_catalog_updated === "function") {
        launcher.on_catalog_updated(catalog);
      }
    }
  }

  on_catalog_topic(machine, message) {
    if (!message || (message.kind !== "snapshot" && message.kind !== "event")) return;
    const catalog = message.payload;
    if (!catalog || typeof catalog !== "object" || !catalog.sections || typeof catalog.sections !== "object") {
      return;
    }
    this.apply_catalog(machine, catalog);
  }

  on_machines_changed() {
    const current = new Set(this.host.machines().map((machine) => machine_key(machine.machine)));
    for (const key of this.known_machines) {
      if (current.has(key)) continue;
      const machine = key === "" ? null : key;
      forget_machine_ui(this.ui, machine);
      this.store.forget_machine(machine);
      this.seen.delete(key);
      this.catalogs.delete(key);
    }
    this.known_machines = current;
    this.rebuild();
  }

  on_selection(selected) {
    this.selection = selection_from_wire(selected);
    const key = selected_session(this.selection);
    if (key) this.reveal(key);
    this.host.redraw();
  }

  on_created(created) {
    this.fresh = { machine: created.machine, id: created.conversation_id };
  }

  // 不覆盖已通过事件推送收到的机器配置，避免晚回来的初始拉取盖掉新值。
  read_agent_settings() {
    const host = this.host;
    return host.run(peers.AGENT_SETTINGS).then(
      (all) => {
        this.agent_settings_failure = null;
        for (const machine of all ?? []) {
          if (!this.agent_settings.has(machine_key(machine.machine))) this.on_agent_settings(machine);
        }
      },
      (error) => {
        this.agent_settings_failure = host.t("error.read_agent_settings", { error: message(error) });
        throw error;
      },
    );
  }

  on_agent_settings(changed) {
    const key = machine_key(changed.machine);
    this.agent_settings.set(key, changed);
    const names =
      changed.state === "ready"
        ? new Map(changed.settings.agents.map((agent) => [agent.id, agent.name.trim()]))
        : null;
    const before = this.agent_names.get(key);
    const unchanged = names ? before != null && same_map(before, names) : before == null;
    if (unchanged) return;
    if (names) this.agent_names.set(key, names);
    else this.agent_names.delete(key);
    this.rebuild();
  }

  async inspect(machine, id) {
    const key = workset_key(machine, id);
    const check = this.workset_checks.get(key) ?? { running: false, last: null };
    check.running = true;
    this.workset_checks.set(key, check);
    let result;
    let error;
    try {
      result = await this.host.call(machine, "workspace.workset.inspect", { workset_id: id }, WORKSET_GIT_TIMEOUT);
    } catch (failure) {
      error = message(failure);
    }
    const done = this.workset_checks.get(key) ?? check;
    done.running = false;
    done.last = error === undefined ? { at: Date.now(), result } : { at: Date.now(), error };
    this.workset_checks.set(key, done);
    this.rebuild();
    if (error !== undefined) throw new Error(error);
    return result;
  }

  refresh_worksets(stale) {
    const present = [];
    for (const { machine } of this.host.machines()) {
      const directory = this.host.workspace_directory(machine);
      if (!directory) continue;
      present.push(...directory.worksets.map((workset) => ({ machine, id: workset.id })));
    }
    const keep = new Set(present.map(({ machine, id }) => workset_key(machine, id)));
    for (const key of [...this.workset_checks.keys()]) {
      if (!keep.has(key)) this.workset_checks.delete(key);
    }
    for (const { machine, id } of due_checks(present, this.workset_checks, stale, Date.now())) {
      this.inspect(machine, id).catch(() => {});
    }
  }

  async open_conversation(key) {
    await this.host.run("smelt.app/show-main-window");
    const opened = await this.host.run("smelt.app/open-view", {
      view: peers.SESSION,
      args: { machine: key.machine, conversation_id: key.id },
    });
    if (!opened) throw new Error(this.host.t("error.no_room"));
  }

  select_project(machine, root) {
    return this.host.run(peers.SELECT_PROJECT, { machine, root });
  }

  async close_conversation(key) {
    await this.host.call(key.machine, "workspace.conversation.delete", { conversation_id: key.id });
  }

  async archive_conversation(key) {
    await this.host.call(key.machine, "workspace.conversation.archive", {
      conversation_id: key.id,
      archived: true,
    });
  }

  commit_rename(target, original, value) {
    const text = value.trim();
    if (text === original.trim()) return;
    const t = this.host.t;
    if (target.kind === "conversation") {
      const renamed = this.host.call(target.key.machine, "workspace.rename", {
        conversation_id: target.key.id,
        terminal_id: null,
        title: text === "" ? null : text,
      });
      this.report_row_failure(target, t("action.rename"), renamed);
      return;
    }
    if (text === "") return;
    const renamed = this.host.call(target.machine, "workspace.workset.rename_preserving_branch", {
      workset_id: target.id,
      task: text,
    });
    this.report_row_failure(target, t("action.rename_workset"), renamed);
  }

  async open_project(machine, raw_root) {
    const host = this.host;
    const style = host.path_style(machine);
    const root = host.path.clean(style, raw_root.trim());
    if (root === "") throw new Error(host.t("error.no_project_dir"));
    const open = (host.workspace_directory(machine)?.projects ?? []).some(
      (project) => host.path.clean(style, project) === root,
    );
    if (open) return this.select_project(machine, root);
    const revision = await host.call(machine, "workspace.project.open", { root });
    // 带上 revision 让会话插件等到目录推到这一版再选中。
    return host.run(peers.SELECT_PROJECT, { machine, root, after: revision });
  }

  async close_project(machine, raw_root) {
    const host = this.host;
    const style = host.path_style(machine);
    const root = host.path.clean(style, raw_root.trim());
    if (root === "") throw new Error(host.t("error.no_project_dir"));
    const directory = host.workspace_directory(machine);
    if (!directory) throw new Error(host.t("error.directory_pending"));
    const closing = conversations_under(directory, host.conversation_facts(machine), (placed) =>
      host.path.clean(style, placed) === root,
    );
    const opened = directory.projects.find((project) => host.path.clean(style, project) === root);
    for (const conversation_id of closing) {
      await host.call(machine, "workspace.conversation.delete", { conversation_id });
    }
    if (opened != null) await host.call(machine, "workspace.project.close", { root: opened });
  }

  session_id_to_copy(machine, session_id) {
    return id_to_copy(this.host.workspace_directory(machine), this.host.session_states(machine), session_id);
  }

  async open_paths(machine, paths) {
    if (machine != null) {
      console.error(`[session-list] 只认本机上拖进来的目录，忽略 ${paths.length} 条路径`);
      return;
    }
    const dirs = [];
    for (const path of paths) {
      if (!dirs.includes(path) && (await this.host.path_kind(path).catch(() => null)) === "dir") dirs.push(path);
    }
    for (const dir of dirs) {
      this.report_failure(this.host.t("action.open_project"), this.open_project(null, dir));
    }
  }

  retire_input(state) {
    this.retired_inputs.push(state);
  }

  release_retired_inputs() {
    for (const state of this.retired_inputs.splice(0)) state.release();
  }

  open_palette() {
    this.palette?.dispose();
    const owner = { palette: true, redraw: () => this.host.redraw(), close: () => this.close_palette(menu) };
    const menu = new NewSession(this, initial_location(this.host, undefined, null), owner);
    this.palette = menu;
    this.host.redraw();
  }

  close_palette(menu) {
    menu.dispose();
    if (this.palette !== menu) return;
    this.palette = null;
    this.host.redraw();
  }

  open_repositories(machine, root, mode, created = null) {
    this.release_retired_inputs();
    this.repositories?.close();
    this.repositories = new Repositories(this, machine, root, mode, created);
    this.host.redraw();
  }

  close_repositories(dialog) {
    for (const state of dialog.fields()) this.retire_input(state);
    if (this.repositories !== dialog) return;
    this.repositories = null;
    this.host.redraw();
  }

  async reveal_in_list(args) {
    const host = this.host;
    const key = listed_session(
      args.machine,
      args.session_id,
      host.workspace_directory(args.machine),
      host.conversation_facts(args.machine),
    );
    if (!key) throw new Error(host.t("error.not_in_list"));
    this.reveal(key);
    this.located = key;
    host.redraw();
    const opened = await host.run("smelt.app/open-view", { view: LIST, args: null });
    if (!opened) throw new Error(host.t("error.no_room_list"));
  }

  async focus_list() {
    const opened = await this.host.run("smelt.app/open-view", { view: LIST, args: { focus: true } });
    if (!opened) throw new Error(this.host.t("error.no_room_list"));
  }

  async pick_projects() {
    const t = this.host.t;
    const roots =
      (await this.host.run("smelt.app/pick-paths", {
        machine: null,
        title: t("pick.title"),
        confirm: t("pick.confirm"),
        files: false,
        multiple: true,
      })) ?? [];
    const results = await Promise.allSettled(roots.map((root) => this.open_project(null, root)));
    const failed = results.filter((result) => result.status === "rejected").map((result) => message(result.reason));
    if (failed.length) throw new Error(failed.join("；"));
  }

  async step_session(forward) {
    const next = step(this.sidebar.order, selected_session(this.selection), forward);
    if (next) await this.open_conversation(next);
  }

  failed(what, error) {
    return this.host.t("error.failed", { what, error });
  }

  notify_error(text) {
    console.error(`[session-list] ${text}`);
    this.host
      .run("smelt.app/notify", { subtitle: this.host.t("error.title"), body: text })
      .catch((error) => console.error(`[session-list] 发通知失败：${message(error)}`));
  }

  report_failure(what, ran) {
    Promise.resolve(ran).catch((error) => this.notify_error(this.failed(what, message(error))));
  }

  report_row_failure(target, what, ran) {
    this.set_failure(target, null);
    Promise.resolve(ran).catch((error) => this.fail_row(target, what, message(error)));
  }

  fail_row(target, what, error) {
    console.error(`[session-list] ${this.failed(what, error)}`);
    this.set_failure(target, { what, error });
  }
}

export function conversations_under(directory, facts, is_root) {
  return directory.conversations
    .filter((_, ix) => {
      const placement = facts[ix]?.placement;
      return placement?.kind === "project" && is_root(placement.root);
    })
    .map((conversation) => conversation.id);
}

// 优先复制 agent 自身对话 id 供 `--resume` 使用，握手或 /resume 可能改变它，因此现取。
export function id_to_copy(directory, states, session_id) {
  const conversation = directory?.conversations.find((candidate) =>
    session_ids(candidate).includes(session_id),
  );
  const acp = conversation?.acp;
  const history = acp && acp.sid === session_id ? acp.history_session_id : null;
  const reported = () => states.find((state) => state.id === session_id)?.conversation_id;
  const id = (history ?? reported() ?? "").trim();
  return id === "" ? session_id : id;
}

export function step(order, current, forward) {
  const count = order.length;
  if (count === 0) return null;
  const at = current ? order.findIndex((key) => same_conversation(key, current)) : -1;
  if (at < 0) return order[forward ? 0 : count - 1];
  return order[forward ? (at + 1) % count : (at + count - 1) % count];
}

function toggle(set, key, on) {
  if (set.has(key) === on) return false;
  if (on) set.add(key);
  else set.delete(key);
  return true;
}

function same_map(a, b) {
  if (a.size !== b.size) return false;
  for (const [key, value] of a) if (b.get(key) !== value) return false;
  return true;
}

