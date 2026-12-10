export function machine_group(path, t, { machine, name, unavailable }, style, directory, now) {
  const archived = directory.conversations
    .filter((conversation) => conversation.archived_at != null)
    .sort((a, b) => b.archived_at - a.archived_at);
  if (archived.length === 0) return null;

  const groups = [];
  for (const conversation of archived) {
    const root = project_of(path, style, directory, conversation);
    const row = archived_row(path, t, style, directory, conversation, root, now);
    const clean = path.clean(style, root);
    const group = groups.find((group) => path.clean(style, group.root) === clean);
    if (group) group.rows.push(row);
    else groups.push({ root, rows: [row] });
  }
  const labels = path.labels(
    style,
    groups.map((group) => group.root),
  );
  return {
    machine,
    name,
    unavailable,
    projects: groups.map((group, index) => ({ root: group.root, label: labels[index], rows: group.rows })),
  };
}

// 已关闭工作树的路径约定为 `<项目>/worktrees/<任务>`，向上两级还原项目根目录。
function project_of(path, style, directory, conversation) {
  const workset =
    conversation.workset_id == null ? null : directory.worksets.find((workset) => workset.id === conversation.workset_id);
  if (workset) return workset.project_root;
  if (conversation.closed_workset_root != null) {
    const worktrees = path.parent(style, conversation.closed_workset_root);
    const root = worktrees == null ? null : path.parent(style, worktrees);
    if (root != null) return root;
  }
  const cwd = cwd_of(conversation);
  return path.project_root_of(style, directory.projects, cwd) ?? cwd;
}

function cwd_of(conversation) {
  return conversation.acp?.cwd ?? conversation.terminals[0]?.cwd ?? "";
}

function archived_row(path, t, style, directory, conversation, project_root, now) {
  const closed_workset =
    conversation.closed_workset_root != null && conversation.workset_id == null
      ? {
          old_root: conversation.closed_workset_root,
          candidates: directory.worksets
            .filter((workset) => path.clean(style, workset.project_root) === path.clean(style, project_root))
            .map((workset) => ({ id: workset.id, label: `${workset.task} · ${workset.branch}` })),
        }
      : null;
  return {
    id: conversation.id,
    title: title_of(t, conversation),
    is_conversation: conversation.acp != null,
    when: archived_when(t, conversation.archived_at, now),
    session_id: conversation.acp != null ? conversation.acp.sid : (conversation.terminals[0]?.id ?? null),
    closed_workset,
  };
}

export function title_of(t, conversation) {
  const first = conversation.terminals[0];
  const title =
    conversation.custom_title ??
    conversation.acp?.session_title ??
    (first ? (first.custom_title ?? first.launch_label) : null);
  if (title != null && title.trim() !== "") return title;
  return t(conversation.acp != null ? "row.untitled" : "row.terminal");
}

const pad = (n) => String(n).padStart(2, "0");

export function archived_when(t, at, now) {
  if (at == null) return "";
  const when = new Date(at * 1000);
  const today = new Date(now * 1000);
  const date = `${pad(when.getMonth() + 1)}-${pad(when.getDate())}`;
  const time =
    when.getFullYear() === today.getFullYear()
      ? `${date} ${pad(when.getHours())}:${pad(when.getMinutes())}`
      : `${when.getFullYear()}-${date}`;
  return t("row.archived_at", { time });
}

export function busy_key(machine, id) {
  return JSON.stringify([machine, id]);
}

export function same_state(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}
