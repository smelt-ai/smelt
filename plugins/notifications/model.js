import { ACTIVATE_SESSION, OWNER, SHOW_MAIN_WINDOW } from "./contract.js";

export const DEFAULT_PREFS = Object.freeze({
  approval: true,
  input: true,
  success: true,
  failure: true,
  bell: true,
});

// 终端主动通知、智能体消息及未知新类型默认放行，不设独立开关。
export function prefsAllows(prefs, kind) {
  switch (kind) {
    case "approval":
    case "input":
    case "success":
    case "failure":
    case "bell":
      return Boolean(prefs[kind]);
    default:
      return true;
  }
}

export function machineColumn(machine) {
  return machine == null ? "" : String(machine);
}

export function machineFromColumn(column) {
  return column ? String(column) : null;
}

export function deliveredKey(machine, sessionId) {
  return `${machineColumn(machine)}\0${sessionId}`;
}

export function notificationId(machine, sessionId) {
  const host = machine == null ? "local" : `remote:${machine}`;
  return `${OWNER}/${host}/${sessionId}`;
}

export function attentionIndex(machines) {
  const primed = new Set();
  const unread = new Set();
  const bySession = new Map();
  for (const entry of machines) {
    if (!Array.isArray(entry?.attention)) continue;
    const machine = entry.machine ?? null;
    primed.add(machineColumn(machine));
    for (const session of entry.attention) {
      if (session.unread != null) unread.add(deliveredKey(machine, session.session_id));
      bySession.set(session.session_id, session.action != null);
    }
  }
  return { primed, unread, bySession };
}

export const TERMINAL_MENU_ICON = "icons/terminal.svg";

const STATUS_RANK = { needs_you: 0, running: 1, idle: 2 };

export function machineRows(entry, deps) {
  const { t, statusOf } = deps;
  const directory = entry?.directory;
  if (!Array.isArray(directory?.conversations)) return [];
  const machine = entry.machine ?? null;
  const states = new Map((entry.states ?? []).map((state) => [state.id, state]));
  const facts = new Map((entry.facts ?? []).map((fact) => [fact.id, fact]));
  const remote = machine != null ? String(entry.name ?? machine) : null;
  const rows = [];
  for (const conversation of directory.conversations) {
    if (conversation?.archived_at != null) continue;
    const ids = conversation.acp
      ? [conversation.acp.sid]
      : (conversation.terminals ?? []).map((terminal) => terminal?.id).filter((id) => typeof id === "string" && id);
    if (ids.length === 0) continue;
    const fact = facts.get(conversation.id);
    const name =
      fact?.name || (conversation.acp ? t("fallback.conversation") : t("fallback.terminal"));
    rows.push({
      machine,
      ids,
      statuses: ids.map((id) => (states.has(id) ? statusOf(states.get(id)) : null) ?? "idle"),
      status: fact?.status ?? "idle",
      title: remote ? `${name} · ${remote}` : name,
      icon: fact?.agent?.icon ?? TERMINAL_MENU_ICON,
    });
  }
  return rows;
}

export function sessionTitle(rows, sessionId) {
  return rows.find((row) => row.ids.includes(sessionId))?.title ?? null;
}

export function statusTitle(attention, running) {
  if (attention === 0 && running === 0) return "";
  if (running === 0) return `${attention}@`;
  if (attention === 0) return String(running);
  return `${attention}@·${running}`;
}

export function statusTooltip(attention, running, t) {
  const attentionText =
    attention === 1 ? t("tooltip.attention.one") : t("tooltip.attention.other", { count: attention });
  const runningText =
    running === 1 ? t("tooltip.running.one") : t("tooltip.running.other", { count: running });
  if (attention === 0 && running === 0) return "smelt";
  if (running === 0) return attentionText;
  if (attention === 0) return runningText;
  return t("tooltip.both", { attention: attentionText, running: runningText });
}

/** @returns {import("smelt/sdk").StatusMenuSpec} */
export function buildMenu(rows, bySession, palette, t) {
  let running = 0;
  const listed = [];
  for (const row of rows) {
    if (row.status === "running") running += 1;
    const raised = row.ids.find((id) => bySession.has(id)) ?? null;
    if (raised === null && row.status === "idle") continue;
    const needsYou = row.status === "needs_you" || row.ids.some((id) => bySession.get(id) === true);
    const own = row.ids[row.statuses.indexOf(row.status)];
    const sessionId = raised ?? own ?? row.ids[0];
    const shown = needsYou ? "needs_you" : row.status === "running" ? "running" : "idle";
    const label = shown === "idle" ? t("status.unread") : t(`status.${shown}`);
    listed.push({
      shown,
      item: {
        type: "action",
        label: `${row.title} — ${label}`,
        icon: { png: row.icon, color: statusColor(shown, palette) },
        command: ACTIVATE_SESSION,
        args: { machine: row.machine, session_id: sessionId },
      },
    });
  }
  listed.sort((a, b) => STATUS_RANK[a.shown] - STATUS_RANK[b.shown]);
  const items = listed.map((entry) => entry.item);
  if (items.length > 0) items.push({ type: "separator" });
  items.push({
    type: "action",
    label: t("menu.show_main_window"),
    icon: null,
    command: SHOW_MAIN_WINDOW,
    args: null,
  });
  return {
    icon: null,
    title: statusTitle(bySession.size, running),
    tooltip: statusTooltip(bySession.size, running, t),
    items,
  };
}

function statusColor(status, palette) {
  if (status === "needs_you") return palette.need;
  if (status === "running") return palette.muted;
  return palette.faint;
}

export function dockBadge(bySession) {
  return bySession.size > 0 ? String(bySession.size) : null;
}

export function permissionLine(permission, t) {
  switch (permission?.kind) {
    case "granted": {
      const banners = Boolean(permission.banners);
      const badge = Boolean(permission.badge);
      const key =
        banners && badge
          ? "permission.granted"
          : badge
            ? "permission.no_banners"
            : banners
              ? "permission.no_badge"
              : "permission.no_banners_or_badge";
      // 全开着也给去系统设置的路：声音、锁屏这些细项在那里改。
      return { text: t(key), severity: banners && badge ? "ok" : "warning", fix: "open_settings" };
    }
    case "not_requested":
      return { text: t("permission.not_requested"), severity: "info", fix: "request" };
    case "denied":
      return { text: t("permission.denied"), severity: "error", fix: "open_settings" };
    case "unavailable":
      return { text: String(permission.reason ?? ""), severity: "error", fix: null };
    default:
      return null;
  }
}
