// 宿主给名册、派生事实和共享状态判断；这里只决定办公室怎样分房间、演哪一出。
export const running = (activity) => activity === "thinking" || activity === "executing";
const priority = { failed: 0, awaiting_approval: 1, waiting_for_user: 2, executing_tool: 3, thinking: 4 };
const activities = { failed: "failed", awaiting_approval: "approval", waiting_for_user: "input", executing_tool: "executing", thinking: "thinking" };
export const identity = (id) => {
  let hash = 0xcbf29ce484222325n;
  for (const byte of new TextEncoder().encode(id)) hash = BigInt.asUintN(64, (hash ^ BigInt(byte)) * 0x100000001b3n);
  return hash;
};

export function buildRooms(machines, { classify, untitled, terminal, ungrouped, catalog = [] }) {
  const result = [];
  const labels = new Map(catalog.map((item) => [item.id, item]));
  for (const machine of machines) {
    const facts = new Map((machine.facts ?? []).map((f) => [f.id, f]));
    const states = new Map((machine.states ?? []).map((s) => [s.id, s]));
    const rooms = new Map();
    for (const conversation of machine.directory?.conversations ?? []) {
      const fact = facts.get(conversation.id);
      if (!fact || fact.automation || fact.placement?.kind === "hidden" || conversation.archived_at != null) continue;
      const root = fact.placement?.root ?? fact.cwd ?? "";
      let room = rooms.get(root);
      if (!room) {
        room = { key: JSON.stringify([machine.machine ?? null, root]), machine: machine.machine ?? null, machine_name: machine.name, root, name: root.split(/[\\/]/).filter(Boolean).at(-1) ?? ungrouped, unavailable: machine.unavailable, workers: [] };
        rooms.set(root, room);
      }
      const ids = conversation.acp ? [conversation.acp.sid] : (conversation.terminals ?? []).map((t) => t.id);
      const current = ids.map((id) => states.get(id)).filter(Boolean);
      const relevant = current.filter((s) => classify(s) != null).sort((a, b) => (priority[a.phase] ?? 5) - (priority[b.phase] ?? 5))[0];
      const activity = machine.online === false || machine.unavailable != null ? "offline" : activities[relevant?.phase] ?? "idle";
      const latest = current.filter((s) => s.runtime && s.turn_events).sort((a, b) => (b.phase_since ?? 0) - (a.phase_since ?? 0))[0];
      const names = [...new Set(current.map((s) => s.provider).filter(Boolean))];
      const fallback = conversation.acp?.agent;
      const provider = names.length > 1 ? names.map((id) => labels.get(id)?.label ?? id).join(" / ") : fact.agent?.label ?? labels.get(fallback)?.label ?? fallback ?? names[0] ?? terminal;
      room.workers.push({
        key: JSON.stringify([room.machine, conversation.id]), conversation: conversation.id,
        title: fact.name ?? conversation.custom_title ?? untitled, provider,
        icon: names.length > 1 ? null : fact.agent?.icon ?? labels.get(fallback)?.icon,
        activity, completed: activity === "idle" && latest?.phase === "succeeded",
        detail: relevant?.pending_question ?? "", look: identity(conversation.id),
      });
    }
    result.push(...rooms.values());
  }
  return result;
}

// 约定来自 plugins/sessions/contract.js；打开已有对话，不创建或重启运行时。
export function sessionTarget(room, worker) {
  return { view: "smelt.sessions/session", args: { machine: room.machine ?? null, conversation_id: worker.conversation } };
}
