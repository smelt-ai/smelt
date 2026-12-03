// 智能体群组插件的纯逻辑：不碰宿主，`bun test` 直接测。

const RESERVED_ALIASES = new Set(["all", "everyone", "here", "user", "system", "group"]);

/** 校验并规范化成员别名，规则同运行时的 `validate_member_alias`。 */
export function normalizeAlias(raw) {
  const cleaned = String(raw ?? "")
    .trim()
    .replace(/^@+/, "")
    .toLowerCase();
  if (!cleaned || cleaned.length > 32) return { ok: false, code: "length" };
  if (!/^[a-z0-9][a-z0-9_-]*$/.test(cleaned)) return { ok: false, code: "format" };
  if (RESERVED_ALIASES.has(cleaned)) return { ok: false, code: "reserved", value: cleaned };
  return { ok: true, value: cleaned };
}

/** 输入框末尾正在打的 `@…`：返回 `@` 后面已经打的部分，不在打就是 `null`。 */
export function activeMentionPrefix(text) {
  const match = String(text ?? "").match(/(?:^|\s)@([a-zA-Z0-9_-]*)$/);
  return match ? match[1].toLowerCase() : null;
}

/** 用选中的别名补全末尾正在打的 `@…`。 */
export function applyMentionSuggestion(text, alias) {
  return String(text ?? "").replace(/(^|\s)@[a-zA-Z0-9_-]*$/, `$1@${alias} `);
}

/** 群按最近有动静的排在前面。 */
export function sortGroups(groups) {
  const activity = (group) => Math.max(group.last_message_at_ms ?? 0, group.updated_at_ms ?? 0);
  return [...(Array.isArray(groups) ? groups : [])].sort(
    (a, b) => activity(b) - activity(a) || String(a.id).localeCompare(String(b.id)),
  );
}

/** 按 id 覆盖或加入消息（新来的、`@` 去向变了的、往前翻出来的），按序号排。 */
export function upsertMessages(existing, incoming) {
  const byId = new Map();
  for (const message of Array.isArray(existing) ? existing : []) byId.set(message.id, message);
  for (const message of Array.isArray(incoming) ? incoming : []) {
    if (message && typeof message === "object" && message.id) byId.set(message.id, message);
  }
  return [...byId.values()].sort((a, b) => (a.seq ?? 0) - (b.seq ?? 0));
}

/**
 * 用户上次发言之后，因为智能体互相唤醒到了上限而没叫醒的成员别名（按出现先后，去重）。
 * 空数组表示没卡在上限上。
 */
export function hopLimitedAliases(messages) {
  const list = Array.isArray(messages) ? messages : [];
  let start = 0;
  for (let i = list.length - 1; i >= 0; i -= 1) {
    if (list[i]?.sender_member_id == null) {
      start = i + 1;
      break;
    }
  }
  const out = [];
  for (const message of list.slice(start)) {
    for (const mention of Array.isArray(message?.mentions) ? message.mentions : []) {
      if (mention.status === "skipped" && mention.reason === "hop_limit" && !out.includes(mention.alias)) {
        out.push(mention.alias);
      }
    }
  }
  return out;
}

/** 短时间：今天的写 `14:05`，别的天写 `11/26 14:05`。 */
export function formatShortTime(ms, now = Date.now()) {
  if (!Number.isFinite(ms) || ms <= 0) return "";
  const d = new Date(ms);
  const hhmm = `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
  const today = new Date(now);
  if (
    d.getFullYear() === today.getFullYear() &&
    d.getMonth() === today.getMonth() &&
    d.getDate() === today.getDate()
  ) {
    return hhmm;
  }
  return `${d.getMonth() + 1}/${d.getDate()} ${hhmm}`;
}

/** 能挂进群的本机对话：没归档的 ACP 对话，去掉已经在群里的。 */
export function linkableConversations(directory, usedSessionIds) {
  const used = usedSessionIds instanceof Set ? usedSessionIds : new Set(usedSessionIds ?? []);
  const out = [];
  for (const conversation of Array.isArray(directory?.conversations) ? directory.conversations : []) {
    const sid = conversation?.acp?.sid;
    if (!sid || used.has(sid) || conversation.archived_at) continue;
    const title = String(
      conversation.custom_title || conversation.acp.session_title || conversation.acp.agent || sid,
    ).trim();
    out.push({ session_id: sid, title, agent: conversation.acp.agent ?? "" });
  }
  return out;
}

/** 从对话标题推一个能用的别名；推不出来就是空的，让用户自己填。 */
export function suggestAliasFromTitle(raw) {
  const slug = String(raw ?? "")
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^[-_]+|[-_]+$/g, "")
    .slice(0, 24);
  return slug && !RESERVED_ALIASES.has(slug) ? slug : "";
}
