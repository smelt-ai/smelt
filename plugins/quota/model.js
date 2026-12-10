export const REFRESH_MS = 5 * 60 * 1000;
export const REFRESH_TIMEOUT_MS = 120 * 1000;
const WARN_PERCENT = 75;

// manual 仅记录用户手点刷新的账户，避免后台定时刷新覆盖额度的风险色。
export function empty_state() {
  return { targets: [], statuses: new Map(), refreshing: new Set(), manual: new Set() };
}

export function restore(state, targets, cached) {
  for (const id of [...state.statuses.keys()]) {
    if (!targets.includes(id)) state.statuses.delete(id);
  }
  state.targets = [...targets];
  for (const [id, status] of cached) state.statuses.set(id, status);
}

export function begin_refresh(state, manual) {
  state.refreshing = manual == null ? new Set(state.targets) : new Set([manual]);
  state.manual = manual == null ? new Set() : new Set([manual]);
}

export function apply(state, results) {
  for (const [id, status] of results) state.statuses.set(id, status);
  state.refreshing = new Set();
  state.manual = new Set();
}

// Pi 里的同服务来源紧跟在该服务自己的账户后面。
function by_service(state, host, ids) {
  const position = (id) => {
    const service = host.quota_target(id)?.service;
    const own = service == null ? -1 : state.targets.indexOf(service);
    if (own >= 0) return own;
    const at = state.targets.indexOf(id);
    return at >= 0 ? at : Number.POSITIVE_INFINITY;
  };
  return ids
    .map((id, index) => ({ id, index, position: position(id) }))
    .sort((a, b) => a.position - b.position || a.index - b.index)
    .map((item) => item.id);
}

export function quota_tone(used_percent) {
  if (used_percent >= 90) return "bad";
  if (used_percent >= WARN_PERCENT) return "need";
  return "muted";
}

export function ring_tone(used_percent) {
  if (used_percent >= 90) return "bad";
  if (used_percent >= 50) return "need";
  return "ok";
}

export function ring_fraction(used_percent) {
  return Math.min(Math.max(used_percent, 0), 100) / 100;
}

export function until_text(t, seconds) {
  const left = Math.max(seconds, 0);
  const days = Math.floor(left / 86_400);
  const hours = Math.floor((left % 86_400) / 3_600);
  const minutes = Math.floor((left % 3_600) / 60);
  if (days > 0) return hours > 0 ? t("duration.days_hours", { days, hours }) : t("duration.days", { days });
  if (hours > 0) return minutes > 0 ? t("duration.hours_minutes", { hours, minutes }) : t("duration.hours", { hours });
  if (minutes > 0) return t("duration.minutes", { minutes });
  return null;
}

export function reset_text(t, window, now_ms) {
  let seconds;
  if (window.resets_at_ms != null) seconds = Math.trunc((window.resets_at_ms - now_ms) / 1000);
  else if (window.reset_after_seconds != null) seconds = window.reset_after_seconds;
  else return null;
  const left = until_text(t, seconds);
  return left == null ? t("resets_soon") : t("resets_in", { time: left });
}

// 相等时取后一个，与 Rust 的 max_by 保持一致。
function worst(windows) {
  return windows.reduce((a, b) => (a == null || b.used_percent >= a.used_percent ? b : a), null);
}

// Antigravity 的环和主用量优先看 Gemini 组，悬停仍保留全部模型组。
function primary_windows(service, windows) {
  if (service !== "antigravity") return windows;
  const gemini = windows.filter((window) => window.scope?.toLowerCase().startsWith("gemini"));
  return gemini.length > 0 ? gemini : windows;
}

export function ring_windows(t, facts, service = null) {
  if (facts.copilot != null) {
    return facts.copilot.limit != null ? [{ label: t("period"), used: facts.used_percent }] : [];
  }
  const windows = primary_windows(service, facts.windows);
  const standard = ["5h", "7d"]
    .map((label) => worst(windows.filter((window) => window.label === label)))
    .filter((window) => window != null)
    .map((window) => ({ label: window.display_label, used: window.used_percent }));
  if (standard.length > 0) return standard;
  const tightest = worst(windows);
  return tightest == null ? [] : [{ label: tightest.display_label, used: tightest.used_percent }];
}

export function quota_hint(t, name, facts, now_ms) {
  const copilot = facts.copilot;
  if (copilot != null) {
    return copilot.limit != null
      ? t("copilot_used", {
          label: name,
          used: copilot.used,
          limit: copilot.limit,
          unit: copilot.unit,
          percent: Math.round(facts.used_percent),
        })
      : t("copilot_remaining", { label: name, remaining: copilot.remaining, unit: copilot.unit });
  }
  const line = (head, windows) =>
    [
      head,
      windows
        .map((window) => {
          const used = Math.round(window.used_percent);
          const reset = reset_text(t, window, now_ms);
          return reset == null
            ? `${window.display_label} ${used}%`
            : t("window_reset", { window: window.display_label, used, reset });
        })
        .join(" · "),
    ]
      .filter((part) => part !== "")
      .join(" ");
  const scopes = [];
  for (const window of facts.windows) {
    if (window.scope != null && !scopes.includes(window.scope)) scopes.push(window.scope);
  }
  return [
    line(
      name,
      facts.windows.filter((window) => window.scope == null),
    ),
    ...scopes.map((scope) =>
      line(
        scope,
        facts.windows.filter((window) => window.scope === scope),
      ),
    ),
  ].join("\n");
}

export function decorate_head(hint, wrap) {
  const [head, ...rest] = hint.split("\n");
  return [wrap(head), ...rest].join("\n");
}

function chip_for(state, host, id, status, now_ms) {
  if (status?.quota == null) return null;
  const target = host.quota_target(id);
  if (target == null) return null;
  const facts = host.quota_facts(status.quota);
  const rings = ring_windows(host.t, facts, target.service);
  const hint = quota_hint(host.t, target.name, facts, now_ms);
  const windows = primary_windows(target.service, facts.windows);
  const narrowed = facts.copilot == null && windows !== facts.windows;
  const used = narrowed ? (worst(windows)?.used_percent ?? 0) : facts.used_percent;
  const text = narrowed ? `${Math.round(used)}%` : facts.short_text;
  return {
    id,
    service: target.service,
    name: target.name,
    icon: target.icon,
    text,
    tone: quota_tone(used),
    hint:
      rings.length > 1
        ? decorate_head(hint, (head) => host.t("rings", { hint: head, outer: rings[0].label, inner: rings[1].label }))
        : hint,
    used,
    rings,
    refreshing: state.manual.has(id),
  };
}

// 同一服务有多个来源时只画用量最高的，防止高风险来源被低用量来源遮住。
export function chips(state, host, now_ms) {
  const ids = by_service(
    state,
    host,
    state.targets.filter((id) => state.statuses.has(id)),
  );
  const result = [];
  for (const id of ids) {
    const chip = chip_for(state, host, id, state.statuses.get(id), now_ms);
    if (chip == null) continue;
    const at = result.findIndex((existing) => existing.service === chip.service);
    if (at < 0) result.push(chip);
    else if (chip.used > result[at].used) result[at] = chip;
  }
  return result;
}

export function popover_entries(state, host, now_ms) {
  const entries = [];
  for (const id of by_service(state, host, state.targets)) {
    const status = state.statuses.get(id);
    const chip = chip_for(state, host, id, status, now_ms);
    if (chip != null) {
      entries.push({ kind: "ready", chip });
      continue;
    }
    const error = status?.error ?? null;
    if (error == null && !state.manual.has(id)) continue;
    const target = host.quota_target(id);
    if (target == null) continue;
    entries.push({
      kind: "pending",
      id,
      name: target.name,
      icon: target.icon,
      refreshing: state.refreshing.has(id),
      error,
    });
  }
  return entries;
}

export function setting_row(state, provider) {
  const status = state.statuses.get(provider.target);
  return {
    id: provider.target,
    enabled: provider.enabled,
    denied: provider.enabled && provider.keychain_denied,
    refreshing: state.refreshing.has(provider.target),
    error: status != null && status.quota == null ? (status.error ?? null) : null,
  };
}

export function enabled_targets(providers) {
  return providers.filter((provider) => provider.enabled).map((provider) => provider.target);
}

export function next_manual(queue) {
  const target = queue.length > 0 ? queue[queue.length - 1] : null;
  queue.length = 0;
  return target;
}
