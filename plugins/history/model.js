export function formatCount(n) {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1)}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1)}K`;
  return String(n);
}

export function formatMonthDayTime(ms) {
  const d = new Date(ms);
  const pad = (v) => String(v).padStart(2, "0");
  return `${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

export function sessionWhen(session, t) {
  const start = session.started_at_ms;
  const last = session.last_active_at_ms;
  if (typeof start === "number" && typeof last === "number") {
    const minutes = Math.trunc((last - start) / 60_000);
    if (minutes >= 1) {
      return t("row.when_ran", { time: formatMonthDayTime(last), minutes });
    }
  }
  if (typeof last === "number") {
    return formatMonthDayTime(last);
  }
  return "";
}

export function rowKey(session) {
  return session.resume_id ? session.resume_id : session.path;
}

export function rowLabels(session, t) {
  const title = session.title;
  const when = sessionWhen(session, t);
  let secondary = when;
  if (session.custom_title != null) {
    secondary = when ? `${session.agent_title} · ${when}` : session.agent_title;
  }
  return { title, secondary };
}

export function summaryFromWire(wire) {
  const custom = wire.custom_title ?? null;
  const agentTitle = wire.title ?? "";
  return {
    title: custom ?? agentTitle,
    path: wire.path ?? "",
    agent_title: agentTitle,
    custom_title: custom,
    resume_id: wire.resume_id ?? "",
    started_at_ms: typeof wire.started_at_ms === "number" ? wire.started_at_ms : null,
    last_active_at_ms: typeof wire.last_active_at_ms === "number" ? wire.last_active_at_ms : null,
    message_count: Number(wire.message_count ?? 0),
    total_tokens: Number(wire.total_tokens ?? 0),
  };
}

export function detailFromWire(wire) {
  const turns = Array.isArray(wire?.turns)
    ? wire.turns.map((turn) => ({
        is_user: Boolean(turn.is_user),
        interrupted: Boolean(turn.interrupted),
        text: turn.text instanceof Blob && turn.text.size > 0 ? turn.text : null,
        tools: Array.isArray(turn.tools) ? turn.tools.map(String) : [],
      }))
    : [];
  return { turns, total: typeof wire?.total === "number" ? wire.total : turns.length };
}

export function listKey(machine, agentId, profileId, cwd) {
  const host = machine == null ? "local" : String(machine);
  return `${host}:${agentId}:${profileId ?? "default"}:${cwd}`;
}

/**
 * @typedef {{ kind: string, profile_id: string | null, label: string }} SourceTab
 */

/**
 * @param {string | null} engineId
 * @param {Array<{ id: string, label: string, kind: string | null, in_history_sources: boolean }>} profiles
 * @param {Array<{ id: string, short_label: string, acp_id: string | null }>} historySources
 * @returns {SourceTab[]}
 */
export function sourceTabs(engineId, profiles, historySources) {
  const tabs = [];
  for (const source of historySources) {
    if (engineId != null && source.acp_id !== engineId) continue;
    tabs.push({
      kind: source.id,
      profile_id: null,
      label: source.short_label,
    });
  }
  if (engineId == null && Array.isArray(profiles)) {
    for (const profile of profiles) {
      if (!profile.kind || !profile.in_history_sources) continue;
      tabs.push({
        kind: profile.kind,
        profile_id: profile.id,
        label: profile.label,
      });
    }
  }
  return tabs;
}

/**
 * @param {SourceTab[]} tabs
 * @param {{ kind: string, profile_id: string | null }} current
 * @param {(tab: SourceTab) => boolean} hasSessions
 * @returns {SourceTab[]}
 */
export function tabsWithSessions(tabs, current, hasSessions) {
  return tabs.filter(
    (tab) =>
      (tab.kind === current.kind && (tab.profile_id ?? null) === (current.profile_id ?? null)) ||
      hasSessions(tab),
  );
}

/**
 * 当前来源读完前不切，防止其他来源先返回抢走选中；用户手动点选的空标签不自动切走。
 * @param {SourceTab[]} tabs
 * @param {{ kind: string, profile_id: string | null }} current
 * @param {boolean} currentLoaded
 * @param {boolean} pickedByUser
 * @param {(tab: SourceTab) => boolean} hasSessions
 * @returns {{ kind: string, profile_id: string | null } | null}
 */
export function fallbackSource(tabs, current, currentLoaded, pickedByUser, hasSessions) {
  if (!currentLoaded) return null;
  const currentTab = tabs.find(
    (tab) =>
      tab.kind === current.kind && (tab.profile_id ?? null) === (current.profile_id ?? null),
  );
  if (currentTab && (pickedByUser || hasSessions(currentTab))) return null;
  const next = tabs.find((tab) => hasSessions(tab));
  return next ? { kind: next.kind, profile_id: next.profile_id ?? null } : null;
}

export function isAgentSession(inAgentSpace, boundDefinition) {
  return inAgentSpace || boundDefinition != null;
}

export function continueLabel(isAgent, t) {
  return isAgent ? t("menu.continue_agent") : t("menu.continue_acp");
}

// `undefined` = 未改动，`null` = 清空恢复默认名，`string` = 新名称。
export function submittedTitle(initial, text) {
  const trimmed = String(text ?? "").trim();
  if (trimmed === String(initial ?? "").trim()) return undefined;
  return trimmed.length > 0 ? trimmed : null;
}

// 和运行时 `profile_id_from_option_id` 同一条约定。
const PROFILE_OPTION_PREFIX = "profile:";

/**
 * 「迁移到」只列新建菜单里那些对话入口：运行时已按本机 CLI 探测筛过，这里不再另探测。
 * 产品智能体不是迁移目标。按目录 `agents` 的顺序排，不跟常用置顶走。
 */
export function handoffTargets(sourceAcpId, sourceProfileId, catalog) {
  if (!catalog || !Array.isArray(catalog.agents) || !catalog.sections) return [];
  const offered = new Set();
  for (const section of [catalog.sections.common, catalog.sections.conversation]) {
    for (const action of section ?? []) {
      if (action?.target === "conversation") offered.add(action.agentOptionId);
    }
  }
  const targets = [];
  for (const option of catalog.agents) {
    if (!offered.has(option.id) || option.agentDefinitionId != null) continue;
    if (option.profile) {
      const profileId = option.id.slice(PROFILE_OPTION_PREFIX.length);
      if (profileId === sourceProfileId) continue;
      targets.push({ agent: option.kind, profile_id: profileId, profile_label: option.label, label: option.label });
    } else {
      if (option.kind === sourceAcpId && sourceProfileId == null) continue;
      targets.push({ agent: option.kind, profile_id: null, profile_label: null, label: option.label });
    }
  }
  return targets;
}

/**
 * @param {Record<string, string> | null | undefined} bindings
 * @param {any} settings
 * @returns {Record<string, string>}
 */
export function knownBindings(bindings, settings) {
  if (!bindings || !settings || !Array.isArray(settings.agents)) return {};
  const known = new Set(settings.agents.map((a) => a.id));
  const out = {};
  for (const [resumeId, defId] of Object.entries(bindings)) {
    if (known.has(defId)) out[resumeId] = defId;
  }
  return out;
}

export function toolSummary(tools) {
  if (!Array.isArray(tools) || tools.length === 0) return null;
  const order = [];
  const counts = new Map();
  for (const name of tools) {
    if (!counts.has(name)) {
      order.push(name);
      counts.set(name, 1);
    } else {
      counts.set(name, counts.get(name) + 1);
    }
  }
  return order
    .map((name) => {
      const n = counts.get(name);
      return n === 1 ? name : `${name} ×${n}`;
    })
    .join(" · ");
}

export function filterSessions(sessions, query) {
  const q = String(query ?? "").trim().toLowerCase();
  if (!q) return sessions;
  return sessions.filter(
    (s) => s.title.toLowerCase().includes(q) || s.agent_title.toLowerCase().includes(q),
  );
}
