// Smelt 对话纯逻辑模块（不 import NSH，直接用 `bun test` 覆盖）。

export const MAX_COMPLETION_ITEMS = 12;
export const PROMPT_RAIL_MAX_TICKS = 11;
export const PROMPT_RAIL_EDGE_FADE = 2;

export function isNewConversationCommand(text) {
  return typeof text === "string" && text.trim().toLowerCase() === "/clear";
}

export function hasSlashCommand(availableCommands, name) {
  if (!Array.isArray(availableCommands) || typeof name !== "string" || !name) return false;
  const target = name.toLowerCase();
  return availableCommands.some((item) => {
    const cmd = Array.isArray(item) ? item[0] : item?.name;
    return typeof cmd === "string" && cmd.toLowerCase() === target;
  });
}

export function canTriggerCompact({ readOnly, dead, supportsCompaction, availableCommands }) {
  if (readOnly || dead) return false;
  return Boolean(supportsCompaction) || hasSlashCommand(availableCommands, "compact");
}

export function shouldUseNativeCompact(text, attachmentCount, supportsCompaction) {
  return (
    Boolean(supportsCompaction) &&
    attachmentCount === 0 &&
    typeof text === "string" &&
    text.trim().toLowerCase() === "/compact"
  );
}

export function isBareCompactEntry(entry) {
  if (!entry || typeof entry !== "object") return false;
  if ("User" in entry) {
    return typeof entry.User === "string" && entry.User.trim().toLowerCase() === "/compact";
  }
  if ("UserWithImages" in entry) {
    const images = entry.UserWithImages?.images;
    if (Array.isArray(images) && images.length > 0) return false;
    return (
      typeof entry.UserWithImages?.text === "string" &&
      entry.UserWithImages.text.trim().toLowerCase() === "/compact"
    );
  }
  return false;
}

/** 对话流断了自动重连的次数预算，规则同 smeltd 重连 provider：最多连续 6 次，连上撑过 30 秒再断才回满。 */
export const RECONNECT_ATTEMPTS = 6;
export const RECONNECT_STABLE_AFTER_MS = 30_000;

/** 只是连接断了（本端读到 EOF、没连上运行时）：会话本身可能还活着，该重新订阅，不该杀进程重启。 */
export function isTransportEnd(snapshot) {
  return snapshot?.phase === "dead" && snapshot.end_kind === "transport_disconnected";
}

/**
 * 对话流关了，这次要不要自动重连。要就返回这次之前已连续失败几次（交给 `waitOnline` 退避），
 * 不要返回 `null`：会话真结束了（provider 失败、被终结……），或次数用完。
 * `usableSince` 是这条流第一次收到活帧的时间，没收到过为 `null`。
 */
export function reconnectAttempt(snapshot, failures, usableSince, now) {
  if (snapshot?.phase === "dead" && !isTransportEnd(snapshot)) return null;
  const previous =
    usableSince != null && now - usableSince >= RECONNECT_STABLE_AFTER_MS ? 0 : failures;
  return previous >= RECONNECT_ATTEMPTS ? null : previous;
}

/** 回合在跑。`connecting` 是智能体还在启动，不是回合：这时发的提问运行时会排队，连上再送。 */
export function isTurnActive(phase) {
  return (
    phase === "thinking" ||
    phase === "executing_tool" ||
    phase === "awaiting_approval" ||
    phase === "waiting_for_user"
  );
}

export function isTaskCompletionToolTitle(title) {
  if (typeof title !== "string") return false;
  const low = title.trim().toLowerCase();
  return low === "task_complete" || low === "attempt_completion" || low === "complete_task";
}

export function stripCodeFence(text) {
  if (typeof text !== "string") return "";
  const trimmed = text.trim();
  if (!trimmed.startsWith("```")) return trimmed;
  const firstNl = trimmed.indexOf("\n");
  if (firstNl < 0) return "";
  let body = trimmed.slice(firstNl + 1);
  if (body.endsWith("```")) {
    body = body.slice(0, -3);
  }
  return body.trim();
}

export function entryKind(entry) {
  if (!entry || typeof entry !== "object") return "unknown";
  if (typeof entry === "string") return entry;
  const keys = Object.keys(entry);
  return keys.length > 0 ? keys[0] : "unknown";
}

export function isUserEntry(entry) {
  if (!entry || typeof entry !== "object") return false;
  return "User" in entry || "UserWithImages" in entry;
}

export function isDividerEntry(entry) {
  if (!entry) return false;
  if (typeof entry === "string") return entry === "TurnDivider" || entry === "Compacted";
  return (
    "Divider" in entry ||
    "NewSession" in entry ||
    "TurnDivider" in entry ||
    "Compacted" in entry ||
    "Compaction" in entry
  );
}

export function isCompletionEntry(entry) {
  if (!entry || typeof entry !== "object" || !("ToolCall" in entry)) return false;
  return isTaskCompletionToolTitle(entry.ToolCall?.title);
}

export function isEventToolEntry(entry) {
  if (!entry || typeof entry !== "object" || !("ToolCall" in entry)) return false;
  const tc = entry.ToolCall;
  return Boolean(tc?.peer || tc?.asked);
}

export function drawsNothing(entry) {
  if (!entry) return true;
  if (typeof entry === "object" && "Assistant" in entry) {
    return !(entry.Assistant?.text ?? "").trim();
  }
  return false;
}

export function isActiveAgentTool(tc) {
  if (!tc) return false;
  if (tc.kind !== "collaborate" && !(Array.isArray(tc.subagents) && tc.subagents.length > 0)) {
    return false;
  }
  if (tc.status === "in_progress" || tc.status === "pending") return true;
  if (Array.isArray(tc.subagents)) {
    return tc.subagents.some((s) => s.status === "running" || s.status === "pending");
  }
  return false;
}

export function foldsIntoTurnSummary(entry) {
  if (!entry || typeof entry !== "object") return false;
  if ("ToolCall" in entry) return !isCompletionEntry(entry);
  if ("Assistant" in entry) return Boolean(entry.Assistant?.thought);
  return false;
}

export function entryUserText(entry) {
  if (!entry || typeof entry !== "object") return "";
  if ("User" in entry) return String(entry.User ?? "");
  if ("UserWithImages" in entry) return String(entry.UserWithImages?.text ?? "");
  return "";
}

/** 提取某条用户提问所在回合的回答开头（用于左侧提问导航悬停预览卡，跳过思考段与工具调用，取最终非空回答）。 */
export function extractTurnAnswerPreview(entries, userLocalIndex, maxChars = 180) {
  if (!Array.isArray(entries) || userLocalIndex < 0) return "";
  let answer = "";
  for (let i = userLocalIndex + 1; i < entries.length; i += 1) {
    const e = entries[i];
    if (isUserEntry(e) || isDividerEntry(e)) break;
    if (e && typeof e === "object" && "Assistant" in e && !e.Assistant?.thought) {
      const raw = String(e.Assistant?.text ?? "").trim();
      if (raw) answer = raw;
    }
  }
  if (!answer) return "";
  const cleaned = answer
    .replace(/```[\s\S]*?```/g, " [code] ")
    .replace(/^[#>*\-\s]+/gm, "")
    .replace(/[*_`~]/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (cleaned.length <= maxChars) return cleaned;
  return `${cleaned.slice(0, maxChars).trimEnd()}…`;
}

/** 还没收到帧的空窗口。 */
export const EMPTY_ENTRY_WINDOW = Object.freeze({
  offset: 0,
  len: 0,
  total: 0,
  revision: 0,
  history_session_id: null,
  acp_session_id: null,
});

/** 快照的条目窗口（SDK `mergeEntryWindow` 的入参）：只取位置和归属，不带条目。 */
export function entryWindowOf(snap) {
  return {
    offset: snap?.entries_offset ?? 0,
    len: Array.isArray(snap?.entries) ? snap.entries.length : 0,
    total: snap?.entries_total ?? 0,
    revision: snap?.snapshot_revision ?? 0,
    history_session_id: snap?.history_session_id ?? null,
    acp_session_id: snap?.acp_session_id ?? null,
    reset: snap?.entries_reset === true,
  };
}

/**
 * `subagent.transcript` 的一页的条目窗口。子会话文件只往后追加，读到的字节数 `cursor` 越大
 * 越新，拿它当修订号：晚到的旧页不会盖掉较新的总数。老运行时不给 `cursor`，记 0。
 */
export function transcriptWindowOf(page) {
  const len = Array.isArray(page?.entries) ? page.entries.length : 0;
  return {
    offset: typeof page?.offset === "number" ? page.offset : 0,
    len,
    total: typeof page?.total === "number" ? page.total : len,
    revision: typeof page?.cursor === "number" ? page.cursor : 0,
    history_session_id: null,
    acp_session_id: null,
  };
}

/** 按 SDK `mergeEntryWindow` 给的拼法拼条目：手里前 `keep` 条 + 新来的 + 手里从 `resume` 起的，截到 `window.len`。 */
export function spliceEntries(current, plan, incoming) {
  const merged = current.slice(0, plan.keep);
  if (plan.take_next) {
    for (const entry of incoming) merged.push(entry);
  }
  for (let ix = Math.max(plan.resume, plan.keep); ix < current.length; ix += 1) {
    merged.push(current[ix]);
  }
  merged.length = Math.min(merged.length, plan.window.len);
  return merged;
}

export function tallyTools(entries, indices) {
  const tally = {
    total: 0,
    reads: 0,
    searches: 0,
    edits: 0,
    commands: 0,
    web: 0,
    subagents: 0,
    other: 0,
    failed: 0,
    running: 0,
  };
  for (const ix of indices) {
    const entry = entries[ix];
    if (!entry || typeof entry !== "object" || !("ToolCall" in entry)) continue;
    const tc = entry.ToolCall;
    if (!tc || isTaskCompletionToolTitle(tc.title)) continue;
    tally.total += 1;
    if (tc.status === "failed") tally.failed += 1;
    if (tc.status === "in_progress" || tc.status === "pending") tally.running += 1;
    switch (tc.kind) {
      case "read":
        tally.reads += 1;
        break;
      case "search":
        tally.searches += 1;
        break;
      case "edit":
      case "delete":
      case "move":
        tally.edits += 1;
        break;
      case "execute":
        tally.commands += 1;
        break;
      case "fetch":
        tally.web += 1;
        break;
      case "collaborate":
        tally.subagents += 1;
        break;
      default:
        tally.other += 1;
        break;
    }
  }
  return tally;
}

function indexTurnTimings(turnTimings) {
  if (!Array.isArray(turnTimings) || turnTimings.length === 0) return null;
  const map = new Map();
  for (const item of turnTimings) {
    if (item && item.user_index != null) {
      map.set(item.user_index, item);
    }
  }
  return map;
}

function turnTimingElapsedMs(turnTimingByUserIndex, globalUserIndex) {
  const timing = turnTimingByUserIndex?.get(globalUserIndex);
  const endedAt = timing?.ended_at_ms ?? timing?.finished_at_ms;
  if (timing && timing.started_at_ms != null && endedAt != null) {
    return Math.max(0, endedAt - timing.started_at_ms);
  }
  return null;
}

/**
 * 将 `entries` 归约为每条的渲染布局元数据（对齐 `view.rs:build_conversation_layout_with_timings`）。
 */
export function buildConversationLayout(
  entries,
  currentTurnActive,
  entriesOffset = 0,
  turnTimings = [],
) {
  const layout = entries.map(() => ({
    finalAnswer: false,
    showSettledThoughtElapsed: false,
    turnFold: null,
    processGroup: null,
  }));

  const turnTimingByUserIndex = indexTurnTimings(turnTimings);

  let start = 0;
  while (start < entries.length) {
    if (isUserEntry(entries[start]) || isDividerEntry(entries[start])) {
      start += 1;
      continue;
    }
    let end = entries.length;
    for (let i = start; i < entries.length; i++) {
      if (isUserEntry(entries[i]) || isDividerEntry(entries[i])) {
        end = i;
        break;
      }
    }
    const closed = end < entries.length || !currentTurnActive;

    let finalIx = null;
    if (closed) {
      for (let i = end - 1; i >= start; i--) {
        const e = entries[i];
        const isAnswer =
          e &&
          typeof e === "object" &&
          "Assistant" in e &&
          !e.Assistant?.thought &&
          Boolean((e.Assistant?.text ?? "").trim());
        if (isAnswer || isCompletionEntry(e)) {
          finalIx = i;
          break;
        }
      }
    }
    if (finalIx !== null) {
      layout[finalIx].finalAnswer = true;
    }

    let turnElapsedMs = null;
    if (closed && turnTimingByUserIndex !== null) {
      let userIndex = null;
      for (let i = start - 1; i >= 0; i--) {
        if (isUserEntry(entries[i])) {
          userIndex = i;
          break;
        }
      }
      if (userIndex !== null) {
        turnElapsedMs = turnTimingElapsedMs(turnTimingByUserIndex, entriesOffset + userIndex);
      }
    }

    const processGroups = [];
    let currentIndices = [];
    for (let ix = start; ix < end; ix++) {
      const e = entries[ix];
      if (drawsNothing(e)) continue;
      const breaksGroup =
        (e && typeof e === "object" && "Assistant" in e && !e.Assistant?.thought) ||
        isCompletionEntry(e) ||
        isEventToolEntry(e) ||
        (e && typeof e === "object" && ("TaskNote" in e || "TurnFailed" in e));
      if (breaksGroup) {
        if (currentIndices.length > 0) {
          processGroups.push(currentIndices);
          currentIndices = [];
        }
      } else {
        currentIndices.push(ix);
      }
    }
    if (currentIndices.length > 0) {
      processGroups.push(currentIndices);
    }
    const toolGroups = processGroups.filter((grp) =>
      grp.some((ix) => entries[ix] && typeof entries[ix] === "object" && "ToolCall" in entries[ix]),
    );

    if (toolGroups.length === 0) {
      for (let ix = start; ix < end; ix++) {
        const e = entries[ix];
        if (e && typeof e === "object" && "Assistant" in e && e.Assistant?.thought) {
          layout[ix].showSettledThoughtElapsed = true;
        }
      }
    }

    let lastVisible = null;
    for (let ix = end - 1; ix >= start; ix--) {
      if (!drawsNothing(entries[ix])) {
        lastVisible = ix;
        break;
      }
    }
    const lastGroup = toolGroups.length > 0 ? toolGroups[toolGroups.length - 1] : null;
    const trailingStandaloneThought =
      !closed &&
      lastVisible !== null &&
      entries[lastVisible] &&
      typeof entries[lastVisible] === "object" &&
      "Assistant" in entries[lastVisible] &&
      Boolean(entries[lastVisible].Assistant?.thought) &&
      (!lastGroup || !lastGroup.includes(lastVisible));

    let soleSegment = null;
    let turnFold = null;
    if (finalIx !== null) {
      let agentRunning = false;
      let hasFoldable = false;
      for (let ix = start; ix < finalIx; ix++) {
        const e = entries[ix];
        if (e && typeof e === "object" && "ToolCall" in e && isActiveAgentTool(e.ToolCall)) {
          agentRunning = true;
        }
        if (foldsIntoTurnSummary(e)) hasFoldable = true;
      }
      if (!agentRunning && hasFoldable) {
        const beforeAnswer = toolGroups.filter((g) => g[0] < finalIx);
        let isSole = false;
        if (beforeAnswer.length === 1) {
          const g = beforeAnswer[0];
          const gFirst = g[0];
          const gLast = g[g.length - 1];
          isSole = true;
          for (let ix = start; ix < finalIx; ix++) {
            if (!drawsNothing(entries[ix]) && (ix < gFirst || ix > gLast)) {
              isSole = false;
              break;
            }
          }
          if (isSole) soleSegment = gFirst;
        }
        if (!isSole) {
          let first = start;
          for (let ix = start; ix < finalIx; ix++) {
            if (!drawsNothing(entries[ix])) {
              first = ix;
              break;
            }
          }
          const spanIndices = [];
          for (let ix = start; ix < finalIx; ix++) spanIndices.push(ix);
          turnFold = {
            first,
            end: finalIx,
            elapsedMs: turnElapsedMs,
            tally: tallyTools(entries, spanIndices),
          };
        }
      }
    }

    if (turnFold) {
      for (let ix = turnFold.first; ix < turnFold.end; ix++) {
        layout[ix].turnFold = turnFold;
      }
    }

    const elapsedOwner = turnFold
      ? null
      : soleSegment !== null
        ? soleSegment
        : trailingStandaloneThought
          ? null
          : lastGroup
            ? lastGroup[0]
            : null;

    for (const grp of toolGroups) {
      const first = grp[0];
      const groupEnd = grp[grp.length - 1] + 1;
      const showElapsed = elapsedOwner === first;
      const info = {
        first,
        end: groupEnd,
        active: !closed,
        showElapsed,
        elapsedMs: showElapsed ? turnElapsedMs : null,
        tally: tallyTools(entries, grp),
      };
      for (const ix of grp) {
        layout[ix].processGroup = info;
      }
    }

    start = end;
  }

  return layout;
}

/**
 * 将 `entries + layout + expandedSets` 投影成虚拟列表可直接渲染的扁平行列表。
 * 折叠的 `turnFold` 或 `processGroup` 压成单行，展开时露出内部行，大幅减少列表项数。
 */
export function buildDisplayRows(
  entries,
  layout,
  entriesOffset,
  expandedTurnFolds,
  expandedProcessGroups,
  lineStats,
  options = {},
) {
  const {
    compactCommandAvailable = false,
    compacting = false,
    turnActive = false,
    turnOutcome = null,
    turnTimings = [],
  } = options ?? {};
  const turnTimingByUserIndex = indexTurnTimings(turnTimings);
  const rows = [];
  let i = 0;
  while (i < entries.length) {
    const entry = entries[i];
    const pres = layout[i];
    if (drawsNothing(entry)) {
      i += 1;
      continue;
    }

    const fold = pres?.turnFold;
    if (fold && i === fold.first) {
      const foldKey = `tf:${entriesOffset + fold.first}`;
      const expanded = expandedTurnFolds.has(foldKey);
      rows.push({
        key: foldKey,
        kind: "turn_fold",
        entryIndex: i,
        globalIndex: entriesOffset + i,
        fold,
        expanded,
      });
      if (!expanded) {
        i = fold.end;
        continue;
      }
    }

    const group = pres?.processGroup;
    if (group && i === group.first) {
      const groupKey = `pg:${entriesOffset + group.first}`;
      const expanded = expandedProcessGroups.has(groupKey);
      const editFiles = collectEditFilesFromRange(entries, group.first, group.end, lineStats);
      rows.push({
        key: groupKey,
        kind: "process_group",
        entryIndex: i,
        globalIndex: entriesOffset + i,
        group,
        editFiles,
        expanded,
      });
      if (!expanded) {
        i = group.end;
        continue;
      }
    }

    rows.push({
      key: `e:${entriesOffset + i}`,
      kind: "entry",
      entryIndex: i,
      globalIndex: entriesOffset + i,
      entry,
      presentation: pres,
      inProcess: Boolean(group),
    });

    if (isBareCompactEntry(entry)) {
      let turnEnd = entries.length;
      let hasVisibleFollowing = false;
      for (let j = i + 1; j < entries.length; j += 1) {
        if (isUserEntry(entries[j]) || isDividerEntry(entries[j])) {
          turnEnd = j;
          break;
        }
        if (!drawsNothing(entries[j])) {
          hasVisibleFollowing = true;
        }
      }
      if (!hasVisibleFollowing) {
        const isLastTurn = turnEnd === entries.length;
        const timing = turnTimingByUserIndex?.get(entriesOffset + i) ?? null;
        const timingUnclosed =
          timing != null &&
          timing.ended_at_ms == null &&
          timing.finished_at_ms == null &&
          timing.outcome == null;
        const effectiveOutcome = timing?.outcome ?? (isLastTurn ? turnOutcome : null);
        if (isLastTurn && turnActive) {
          if (compacting) {
            rows.push({
              key: `cs:${entriesOffset + i}`,
              kind: "compact_status",
              entryIndex: i,
              globalIndex: entriesOffset + i,
              active: true,
              elapsedMs: null,
            });
          }
        } else if (
          compactCommandAvailable &&
          !timingUnclosed &&
          (effectiveOutcome == null || effectiveOutcome === "succeeded")
        ) {
          rows.push({
            key: `cs:${entriesOffset + i}`,
            kind: "compact_status",
            entryIndex: i,
            globalIndex: entriesOffset + i,
            active: false,
            elapsedMs: turnTimingElapsedMs(turnTimingByUserIndex, entriesOffset + i),
          });
        }
      }
    }

    i += 1;
  }
  return rows;
}

// ---- @ / 补全（对齐 smelt-ui/src/acp_completion.rs） ----

export function detectCompletionTrigger(beforeCursor) {
  if (typeof beforeCursor !== "string" || beforeCursor.length === 0) return null;
  for (let i = beforeCursor.length - 1; i >= 0; i--) {
    const ch = beforeCursor[i];
    if (/\s/.test(ch)) break;
    if (ch !== "@" && ch !== "/") continue;
    if (i === 0 || /\s/.test(beforeCursor[i - 1])) {
      return {
        kind: ch === "@" ? "at" : "slash",
        start: i,
        needle: beforeCursor.slice(i + 1).toLowerCase(),
      };
    }
  }
  return null;
}

function meaningfulHint(value) {
  const trimmed = String(value ?? "").trim();
  if (!trimmed || /^[.…]+$/.test(trimmed)) return "";
  return trimmed;
}

function matchRank(value, needle) {
  const low = value.toLowerCase();
  const pos = needle ? low.indexOf(needle) : 0;
  let quality = 2;
  if (!needle || low.startsWith(needle)) {
    quality = 0;
  } else if (low.split(/[\/\-_.]/).some((part) => part.startsWith(needle))) {
    quality = 1;
  }
  return [quality, pos < 0 ? 1e9 : pos, low];
}

function compareTuples(a, b) {
  const n = Math.min(a.length, b.length);
  for (let i = 0; i < n; i++) {
    if (a[i] < b[i]) return -1;
    if (a[i] > b[i]) return 1;
  }
  return 0;
}

function fileRank(path, needle) {
  const hidden = path.split("/").some((p) => p.startsWith(".")) ? 1 : 0;
  const depth = (path.match(/\//g) ?? []).length;
  const trimmed = path.endsWith("/") ? path.slice(0, -1) : path;
  const slash = trimmed.lastIndexOf("/");
  const basename = slash >= 0 ? trimmed.slice(slash + 1) : trimmed;
  const [quality, pos] = matchRank(basename, needle);
  const fileKind = path.endsWith("/") ? 0 : 1;
  return [quality, hidden, pos, fileKind, depth, path.toLowerCase()];
}

export function buildCompletionCandidates(trigger, files, commands, builtinDescriptions = {}) {
  if (!trigger) return [];
  const needle = trigger.needle ?? "";
  if (trigger.kind === "slash") {
    const builtins = [
      ["clear", builtinDescriptions.clear ?? "Start a new conversation"],
      ["compact", builtinDescriptions.compact ?? "Compact conversation context"],
      ["handoff", builtinDescriptions.handoff ?? "Hand off to another agent"],
      ["shake", builtinDescriptions.shake ?? "Prune stale context"],
    ];
    const list = [];
    const seen = new Set();
    for (const item of commands ?? []) {
      const name = Array.isArray(item) ? item[0] : item?.name;
      const desc = Array.isArray(item) ? item[1] : item?.description;
      if (!name || name.toLowerCase() === "clear") continue;
      seen.add(name.toLowerCase());
      list.push([name, desc ?? ""]);
    }
    for (const [name, desc] of builtins) {
      if (!seen.has(name.toLowerCase())) {
        seen.add(name.toLowerCase());
        list.push([name, desc]);
      }
    }
    return list
      .filter(([name]) => !needle || name.toLowerCase().includes(needle))
      .map((item) => ({ item, rank: matchRank(item[0], needle) }))
      .sort((a, b) => compareTuples(a.rank, b.rank))
      .slice(0, MAX_COMPLETION_ITEMS)
      .map(({ item: [name, desc] }) => ({
        label: `/${name}`,
        insert: `/${name} `,
        hint: meaningfulHint(desc),
      }));
  }

  return (files ?? [])
    .filter((p) => !needle || p.toLowerCase().includes(needle))
    .map((p) => ({ p, rank: fileRank(p, needle) }))
    .sort((a, b) => compareTuples(a.rank, b.rank))
    .slice(0, MAX_COMPLETION_ITEMS)
    .map(({ p }) => ({
      label: `@${p}`,
      insert: p.endsWith("/") ? `@${p}` : `@${p} `,
      hint: "",
    }));
}

// ---- 模型搜索与配置叠加（对齐 model_popover.rs & view.rs） ----

export function subsequenceScore(haystack, query) {
  const q = String(query ?? "").trim().toLowerCase();
  if (!q) return 0;
  const chars = Array.from(String(haystack ?? ""));
  const folded = chars.map((c) => c.toLowerCase());
  const qChars = Array.from(q);
  let best = null;
  for (let start = 0; start < folded.length; start++) {
    if (folded[start] !== qChars[0]) continue;
    let total = 0;
    let prev = -1;
    let matched = 0;
    for (let i = start; i < folded.length && matched < qChars.length; i++) {
      if (folded[i] !== qChars[matched]) continue;
      let points = 10;
      if (prev >= 0 && prev + 1 === i) points += 12;
      const prevCh = i > 0 ? chars[i - 1] : null;
      const isWordStart =
        prevCh === null ||
        /[\s\-_/.:()]/.test(prevCh) ||
        (prevCh === prevCh.toLowerCase() &&
          prevCh !== prevCh.toUpperCase() &&
          chars[i] === chars[i].toUpperCase() &&
          chars[i] !== chars[i].toLowerCase());
      if (isWordStart) points += 8;
      const skipped = prev < 0 ? i : i - prev - 1;
      total += points - skipped;
      prev = i;
      matched += 1;
    }
    if (matched === qChars.length && (best === null || total > best)) {
      best = total;
    }
  }
  return best;
}

export function modelLabelWithProvider(value, name) {
  const slash = String(value ?? "").indexOf("/");
  if (slash > 0 && slash < String(value).length - 1) {
    const provider = String(value).slice(0, slash);
    return `${provider} · ${name}`;
  }
  return String(name ?? "");
}

export function composerModelLabel(model, fallbackShort) {
  if (!model) return fallbackShort;
  if (model.current_name && model.current_name.trim()) return model.current_name;
  if (model.current_value && model.current_value.trim()) return model.current_value;
  return fallbackShort;
}

export function selectedProviderGroup(model) {
  const groups = model?.provider_groups ?? [];
  if (groups.length === 0) return null;
  return (
    groups.find((g) => (g.options ?? []).some(([v]) => v === model.current_value)) ??
    groups.find((g) => (g.options ?? []).some(([, n]) => n === model.current_name)) ??
    groups[0]
  );
}

export function buildVisibleModels(model, activeProviderId, query) {
  if (!model) return [];
  const trimmed = String(query ?? "").trim();
  const groups = model.provider_groups ?? [];
  if (groups.length > 1) {
    if (!trimmed) {
      const group =
        (activeProviderId ? groups.find((g) => g.id === activeProviderId) : null) ??
        selectedProviderGroup(model) ??
        groups[0];
      if (!group) return [];
      return (group.options ?? []).map(([value, label]) => ({
        value,
        label,
        providerTag: null,
      }));
    }
    const scored = [];
    let order = 0;
    for (const group of groups) {
      for (const [value, label] of group.options ?? []) {
        const s1 = subsequenceScore(label, trimmed);
        const s2Raw = subsequenceScore(`${group.name} ${label}`, trimmed);
        const s2 = s2Raw !== null ? Math.trunc(s2Raw / 2) : null;
        const points = s1 !== null && s2 !== null ? Math.max(s1, s2) : (s1 ?? s2);
        if (points !== null) {
          scored.push({ points, order, value, label, providerTag: group.name });
        }
        order += 1;
      }
    }
    scored.sort((a, b) => b.points - a.points || a.order - b.order);
    return scored.map(({ value, label, providerTag }) => ({ value, label, providerTag }));
  }

  const options = groups.length === 1 ? (groups[0].options ?? []) : (model.options ?? []);
  const grouped = groups.length > 0;
  const scored = [];
  options.forEach(([value, name], ix) => {
    const label = grouped ? name : modelLabelWithProvider(value, name);
    const s1 = subsequenceScore(label, trimmed);
    const s2Raw = subsequenceScore(value, trimmed);
    const s2 = s2Raw !== null ? Math.trunc(s2Raw / 2) : null;
    const points = s1 !== null && s2 !== null ? Math.max(s1, s2) : (s1 ?? s2);
    if (points !== null) {
      scored.push({ points, ix, value, label, providerTag: null });
    }
  });
  scored.sort((a, b) => b.points - a.points || a.ix - b.ix);
  return scored.map(({ value, label, providerTag }) => ({ value, label, providerTag }));
}

export function isThinkingConfig(config) {
  if (!config || config.boolean != null || (config.options?.length ?? 0) < 2) return false;
  const id = String(config.config_id ?? "").toLowerCase();
  return (
    Boolean(config.is_thought_level) ||
    config.smelt === "thinking_level" ||
    id === "thinking_level" ||
    id === "reasoning_effort" ||
    id === "effort"
  );
}

export function buildInitialPrompt(pendingPrompt) {
  if (typeof pendingPrompt !== "string" || pendingPrompt.trim().length === 0) {
    return null;
  }
  return { text: pendingPrompt, images: [] };
}

/**
 * 新对话的启动参数。
 * @param {{
 *   sessionId: string,
 *   cwd: string | null,
 *   launchSpec: unknown,
 *   agentId: string,
 *   dirAcp?: any,
 *   directSpec?: { binding?: unknown } | null,
 *   start?: { fork?: { provider_session_id?: string | null, cut?: unknown } | null } | null,
 *   initialConfig?: [string, string][],
 * }} params
 */
export function buildAcpLaunchPayload({
  sessionId,
  cwd,
  launchSpec,
  agentId,
  dirAcp = null,
  directSpec = null,
  start = null,
  initialConfig = [],
}) {
  const cfgMap = new Map();
  for (const [k, v] of initialConfig ?? []) cfgMap.set(k, v);
  for (const [k, v] of dirAcp?.config_values ?? []) cfgMap.set(k, v);

  return {
    id: sessionId,
    cwd: cwd ?? null,
    launch: launchSpec,
    engine_kind: agentId,
    ephemeral_env: {},
    resume_id: dirAcp?.history_session_id ?? null,
    fork_id: start?.fork?.provider_session_id ?? null,
    fork_cut: start?.fork?.cut ?? null,
    retained_entries_end: 0,
    conversation_binding: directSpec?.binding ?? { type: "direct" },
    pending_agent_preset: dirAcp?.pending_agent_preset ?? null,
    initial_config: [...cfgMap.entries()],
    initial_prompt: buildInitialPrompt(dirAcp?.pending_prompt),
  };
}

export function applyPendingConfigSelection(pending, configId, valueId, confirmedValue) {
  const next = pending.filter(([id]) => id !== configId);
  if (confirmedValue !== valueId) {
    next.push([configId, valueId]);
  }
  return next;
}

export function confirmedConfigValue(configId, configs, model) {
  if (model && (configId === model.config_id || configId === "model") && model.current_value) {
    return model.current_value;
  }
  const cfg = (configs ?? []).find((c) => c.config_id === configId);
  if (!cfg) return null;
  const opt = (cfg.options ?? []).find(([, name]) => name === cfg.current_name);
  return opt ? opt[0] : null;
}

export function reconcilePendingConfigValues(pending, configs, model) {
  return pending.filter(([id, val]) => confirmedConfigValue(id, configs, model) !== val);
}

export function overlayModelState(model, pending) {
  if (!model) return null;
  const hit = pending.find(([id]) => id === model.config_id || id === "model");
  if (!hit) return model;
  const opt = (model.options ?? []).find(([v]) => v === hit[1]);
  if (!opt) return model;
  return { ...model, current_value: opt[0], current_name: opt[1] };
}

export function overlaySessionConfigs(configs, pending) {
  return (configs ?? []).map((cfg) => {
    const hit = pending.find(([id]) => id === cfg.config_id);
    if (!hit) return cfg;
    const opt = (cfg.options ?? []).find(([v]) => v === hit[1]);
    if (!opt) return cfg;
    return {
      ...cfg,
      current_name: opt[1],
      ...(cfg.boolean != null ? { boolean: hit[1] === "true" } : {}),
    };
  });
}

// ---- PromptRail 滑动窗口（对齐 prompt_rail.rs） ----

export function computePromptRailWindow(
  prompts,
  readingGlobalIndex,
  maxVisible = PROMPT_RAIL_MAX_TICKS,
  windowStartOverride = null,
) {
  const total = prompts.length;
  if (total === 0 || maxVisible < 2) {
    return { items: [], start: 0, clippedTop: false, clippedBottom: false };
  }
  if (total <= maxVisible) {
    return {
      items: prompts.map((p, slot) => ({ ...p, slot, edgeFactor: 1 })),
      start: 0,
      clippedTop: false,
      clippedBottom: false,
    };
  }
  let start;
  if (windowStartOverride != null && Number.isFinite(windowStartOverride)) {
    start = Math.max(0, Math.min(total - maxVisible, Math.round(windowStartOverride)));
  } else {
    const readingPos = Math.max(
      0,
      prompts.findIndex((p) => p.globalIndex === readingGlobalIndex),
    );
    const half = Math.floor(maxVisible / 2);
    start = Math.max(0, readingPos - half);
    if (start + maxVisible > total) {
      start = total - maxVisible;
    }
  }
  const end = start + maxVisible;
  const clippedTop = start > 0;
  const clippedBottom = end < total;
  const items = [];
  for (let i = start; i < end; i++) {
    const slot = i - start;
    let edgeFactor = 1;
    if (clippedTop && slot < PROMPT_RAIL_EDGE_FADE) {
      edgeFactor = (slot + 1) / (PROMPT_RAIL_EDGE_FADE + 1);
    } else if (clippedBottom && maxVisible - 1 - slot < PROMPT_RAIL_EDGE_FADE) {
      edgeFactor = (maxVisible - slot) / (PROMPT_RAIL_EDGE_FADE + 1);
    }
    items.push({ ...prompts[i], slot, edgeFactor });
  }
  return { items, start, clippedTop, clippedBottom };
}

/** 连续滚动模式下，根据当前 `scrollY` 计算刻度边缘缩放、迷你滚动条滑块与当前光标下的提问索引。 */
export function computePromptRailScrollMetrics({
  total,
  scrollY,
  viewportHeight,
  pitch,
  tickHeight,
  padY,
  edgeFadeTicks = PROMPT_RAIL_EDGE_FADE,
  trackInset = 6,
}) {
  if (total <= 0) {
    return {
      contentHeight: 0,
      maxScroll: 0,
      canScroll: false,
      canScrollUp: false,
      canScrollDown: false,
      thumbTop: trackInset,
      thumbHeight: 0,
    };
  }
  const gap = Math.max(0, pitch - tickHeight);
  const contentHeight = total * pitch - gap + padY * 2;
  const maxScroll = Math.max(0, contentHeight - viewportHeight);
  const clampedY = Math.max(0, Math.min(maxScroll, scrollY));
  const canScroll = maxScroll > 1;
  const canScrollUp = canScroll && clampedY > 1;
  const canScrollDown = canScroll && clampedY < maxScroll - 1;
  const trackHeight = Math.max(0, viewportHeight - trackInset * 2);
  const thumbHeight = canScroll
    ? Math.max(16, Math.min(trackHeight, Math.round((viewportHeight / contentHeight) * trackHeight)))
    : 0;
  const progress = maxScroll > 0 ? clampedY / maxScroll : 0;
  const thumbTop = trackInset + Math.round((trackHeight - thumbHeight) * progress);
  return {
    contentHeight,
    maxScroll,
    canScroll,
    canScrollUp,
    canScrollDown,
    thumbTop,
    thumbHeight,
    fadeZone: edgeFadeTicks * pitch,
  };
}

export function promptRailEdgeFactor({
  index,
  scrollY,
  viewportHeight,
  pitch,
  tickHeight,
  padY,
  fadeZone,
  canScrollUp,
  canScrollDown,
}) {
  if (!canScrollUp && !canScrollDown) return 1;
  const centerY = padY + index * pitch + tickHeight / 2;
  if (canScrollUp) {
    const distTop = centerY - scrollY;
    if (distTop < fadeZone) {
      return Math.max(0.25, Math.min(1, distTop / fadeZone));
    }
  }
  if (canScrollDown) {
    const distBot = scrollY + viewportHeight - centerY;
    if (distBot < fadeZone) {
      return Math.max(0.25, Math.min(1, distBot / fadeZone));
    }
  }
  return 1;
}

// ---- Diff 提取与统计（对齐 edit_diff.rs） ----

export function compactPathLeaf(path) {
  const parts = String(path ?? "")
    .split(/[\/\\]/)
    .filter(Boolean);
  return parts.length > 0 ? parts[parts.length - 1] : String(path ?? "");
}

export function relativePathToCwd(path, cwd) {
  if (!cwd) return path;
  const normCwd = cwd.endsWith("/") || cwd.endsWith("\\") ? cwd : `${cwd}/`;
  if (path.startsWith(normCwd)) return path.slice(normCwd.length);
  return path;
}

/** `lineStats(diff)` 给出一处改动（工具输出里的 `Diff`）的 `{ added, removed }`，运行时传 `diffPartStats`。 */
export function collectEditFilesFromTool(tc, lineStats) {
  const byPath = new Map();
  const order = [];
  for (const part of tc?.output ?? []) {
    if (!part || typeof part !== "object" || !("Diff" in part)) continue;
    const d = part.Diff;
    if (!d?.path) continue;
    const stats = lineStats(d);
    let file = byPath.get(d.path);
    if (!file) {
      file = {
        path: d.path,
        label: compactPathLeaf(d.path),
        added: 0,
        removed: 0,
        edits: [],
      };
      byPath.set(d.path, file);
      order.push(file);
    }
    file.added += stats.added;
    file.removed += stats.removed;
    file.edits.push({ old: d.old_text ?? null, new: d.new_text ?? "" });
  }
  return order;
}

export function collectEditFilesFromRange(entries, start, end, lineStats) {
  const byPath = new Map();
  const order = [];
  for (let i = start; i < end; i++) {
    const e = entries[i];
    if (!e || typeof e !== "object" || !("ToolCall" in e)) continue;
    for (const f of collectEditFilesFromTool(e.ToolCall, lineStats)) {
      let existing = byPath.get(f.path);
      if (!existing) {
        existing = { ...f, edits: [...f.edits] };
        byPath.set(f.path, existing);
        order.push(existing);
      } else {
        existing.added += f.added;
        existing.removed += f.removed;
        existing.edits.push(...f.edits);
      }
    }
  }
  return order;
}

// ---- 统计与格式化 ----

export function usagePercent(used, size) {
  if (!size) return 0;
  return Math.min(100, Math.round((used / size) * 100));
}

export function compactTokenCount(n) {
  const fmt = (val, suffix) => {
    const rounded = Math.round(val * 10) / 10;
    return Number.isInteger(rounded) ? `${rounded}${suffix}` : `${rounded.toFixed(1)}${suffix}`;
  };
  if (n >= 1_000_000) return fmt(n / 1_000_000, "M");
  if (n >= 1_000) return fmt(n / 1_000, "k");
  return String(n ?? 0);
}

export function formatDuration(ms) {
  if (ms == null || ms < 0) return "";
  const totalSec = Math.floor(ms / 1000);
  if (totalSec < 60) return `${Math.max(1, totalSec)}s`;
  const m = Math.floor(totalSec / 60);
  const s = totalSec % 60;
  return s > 0 ? `${m}m ${s}s` : `${m}m`;
}

export function runningSubagents(subagents) {
  return (subagents ?? []).filter((s) => s?.status === "running" || s?.status === "pending");
}

/** Pi 会话命令列表里技能条目的前缀：技能 `foo` 的命令是 `/skill:foo`。 */
const SKILL_COMMAND_PREFIX = "skill:";

/**
 * 会话实际加载的技能：会话自己报的命令（`[名字, 说明]`）里 `skill:` 开头的那些。
 * 别家引擎的命令不分技能和普通命令，一条也不算。
 */
export function sessionSkills(commands) {
  return (commands ?? []).flatMap(([command, description]) =>
    typeof command === "string" && command.startsWith(SKILL_COMMAND_PREFIX)
      ? [{ command, name: command.slice(SKILL_COMMAND_PREFIX.length), description }]
      : [],
  );
}

export function runningBackgroundTasks(tasks) {
  return (tasks ?? []).filter((t) => t?.status === "running");
}

/**
 * 合并省略了信封的快照帧。宿主（`smelt-acp`）发来省略帧时已经去掉了信封键，
 * 本帧带的键都是这一帧的权威值，没带的沿用上一份；不在这里列哪些是信封字段。
 */
export function mergeEnvelope(prev, incoming) {
  if (!prev || !incoming?.envelope_omitted) return incoming;
  return { ...prev, ...incoming, envelope_omitted: false };
}

function shallowEqualRecord(a, b) {
  if (a === b) return true;
  if (!a || !b || typeof a !== "object" || typeof b !== "object") return false;
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  for (const k of keysA) {
    if (a[k] !== b[k]) return false;
  }
  return true;
}

export function turnTimingsEqual(a, b) {
  if (a === b) return true;
  const listA = Array.isArray(a) ? a : [];
  const listB = Array.isArray(b) ? b : [];
  if (listA.length !== listB.length) return false;
  for (let i = 0; i < listA.length; i++) {
    if (!shallowEqualRecord(listA[i], listB[i])) return false;
  }
  return true;
}

export function isStreamingMetaUnchanged(prev, merged) {
  if (!prev || !merged) return false;
  return (
    prev.phase === merged.phase &&
    prev.replaying_history === merged.replaying_history &&
    prev.end_reason === merged.end_reason &&
    prev.end_kind === merged.end_kind &&
    prev.end_code === merged.end_code &&
    prev.acp_session_id === merged.acp_session_id &&
    prev.history_session_id === merged.history_session_id &&
    prev.history_abandoned === merged.history_abandoned &&
    prev.supports_image === merged.supports_image &&
    prev.supports_compaction === merged.supports_compaction &&
    prev.supports_native_queue === merged.supports_native_queue &&
    prev.supports_rewind === merged.supports_rewind &&
    prev.compacting === merged.compacting &&
    prev.completed_unread === merged.completed_unread &&
    prev.turn_outcome === merged.turn_outcome &&
    prev.usage_cached_read === merged.usage_cached_read &&
    prev.usage_cost === merged.usage_cost &&
    prev.history_error === merged.history_error &&
    prev.history_omitted === merged.history_omitted &&
    shallowEqualRecord(prev.usage ?? null, merged.usage ?? null) &&
    shallowEqualRecord(prev.provider_retry ?? null, merged.provider_retry ?? null)
  );
}

export function consumeComposerRestore(lastRev, incomingRev, incomingTexts, incomingImages) {
  if (!incomingRev || incomingRev <= lastRev) {
    return { lastRevision: lastRev, restoreTexts: null, restoreImages: null };
  }
  return {
    lastRevision: incomingRev,
    restoreTexts: Array.isArray(incomingTexts) && incomingTexts.length > 0 ? incomingTexts : null,
    restoreImages: Array.isArray(incomingImages) && incomingImages.length > 0 ? incomingImages : null,
  };
}

// ---- 配置项当前档位 ----

export function selectedConfigIndex(cfg) {
  const opts = cfg?.options ?? [];
  if (opts.length === 0) return 0;
  const ix = opts.findIndex(([, name]) => name === cfg?.current_name);
  return ix >= 0 ? ix : 0;
}

// ---- 空对话布局 ----

/** 这次启动会带来正文：续接历史、分叉，或带着首条提问。 */
export function launchBringsContent({ dirAcp, start }) {
  return Boolean(
    dirAcp?.history_session_id ||
      start?.fork?.provider_session_id ||
      buildInitialPrompt(dirAcp?.pending_prompt),
  );
}

/**
 * 空对话：输入框放中间。会带来正文的启动，连上并重放完之前不知道空不空，按有内容排；
 * 其余启动从第一帧起就是空的。
 */
export function showsEmptyWelcome({
  embedded,
  phase,
  replayingHistory,
  bringsContent,
  connectFailed,
  loadingOlder,
  entryCount,
  loadedOffset,
}) {
  if (embedded || connectFailed || loadingOlder || entryCount > 0 || loadedOffset > 0) return false;
  if (phase === "dead" || isTurnActive(phase)) return false;
  return !(bringsContent && (phase === "connecting" || replayingHistory));
}

// ---- 输入框运行态顶边扫光模式与颜色透明度（composer.tsx 与 model.test.mjs 共用） ----

/** 停止按钮外圈：不在跑、等你时不画；在跑时转，失焦或要求减弱动态时静着（画着不转，不要帧）。 */
export function stopRingMode({ turnActive, awaitingUser, windowActive, reduceMotion }) {
  if (!turnActive || awaitingUser) return "off";
  if (reduceMotion || !windowActive) return "still";
  return "spin";
}

/** 外圈比 28 的圆按钮每边外扩 3。 */
export const STOP_RING_INSET = 3;
export const STOP_RING_SIZE = 28 + STOP_RING_INSET * 2;

/** 外圈：一整圈淡轨，加一段四分之一圈的亮弧，都用正文色（在跑不配色）。 */
export function stopRingMarkup(color) {
  const c = STOP_RING_SIZE / 2;
  const r = c - 0.75;
  return (
    `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${STOP_RING_SIZE} ${STOP_RING_SIZE}">` +
    `<circle cx="${c}" cy="${c}" r="${r}" fill="none" stroke="${color}" stroke-opacity="0.16" stroke-width="1.5"/>` +
    `<path d="M${c} ${c - r} A${r} ${r} 0 0 1 ${c + r} ${c}" fill="none" stroke="${color}" stroke-width="1.5" stroke-linecap="round"/>` +
    `</svg>`
  );
}

export function colorWithAlpha(color, alpha) {
  if (typeof color !== "string") return color;
  const numeric = Number(alpha);
  const clamped = Math.max(0, Math.min(1, Number.isFinite(numeric) ? numeric : 1));
  const trimmed = color.trim();
  if (/^#[0-9a-fA-F]{6}$/.test(trimmed)) {
    const aa = Math.round(clamped * 255)
      .toString(16)
      .padStart(2, "0");
    return `${trimmed}${aa}`;
  }
  if (/^#[0-9a-fA-F]{3}$/.test(trimmed)) {
    const [, r, g, b] = trimmed;
    const aa = Math.round(clamped * 255)
      .toString(16)
      .padStart(2, "0");
    return `#${r}${r}${g}${g}${b}${b}${aa}`;
  }
  const rgbMatch = trimmed.match(
    /^rgba?\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)(?:\s*,\s*[\d.]+\s*)?\)$/i,
  );
  if (rgbMatch) {
    const a = Math.round(clamped * 1000) / 1000;
    return `rgba(${rgbMatch[1]}, ${rgbMatch[2]}, ${rgbMatch[3]}, ${a})`;
  }
  return color;
}

/**
 * 发送消息或点击「回到最新」后的贴底控制器。
 *
 * `nsh-core` 的 `<List>` 在 `splice`（回显用户气泡 / 流式追加行）时会取消飞行中的
 * 平滑滚动 `pin`，且单次 `queueMicrotask` 跑在布局测量之前。因此：
 * - 触发时默认立刻 `animated: false` 落到底部（同帧 `jump` 激活原生底部吸附）；
 * - 在随后的短窗口内，每次新行落地 / 流式增长 / 视口回退都经 `requestAnimationFrame`
 *   合并到布局测量完成后再贴一次底；
 * - 用户一旦滚轮滚动、使用左侧刻度条、切会话或超时，立即退出贴底不抢控制权。
 */
export function createBottomStickController({
  scrollToEnd,
  setAtLatest,
  requestFrame = (fn) => requestAnimationFrame(fn),
  cancelFrame = (id) => cancelAnimationFrame(id),
  setTimer = (fn, ms) => setTimeout(fn, ms),
  clearTimer = (id) => clearTimeout(id),
  windowMs = 3000,
}) {
  let active = false;
  let rafId = null;
  let timerId = null;

  const cancelScheduled = () => {
    if (rafId != null) {
      cancelFrame(rafId);
      rafId = null;
    }
    if (timerId != null) {
      clearTimer(timerId);
      timerId = null;
    }
  };

  const scheduleFollowUp = () => {
    if (!active || rafId != null) return;
    rafId = requestFrame(() => {
      rafId = null;
      if (!active) return;
      scrollToEnd({ animated: false });
      setAtLatest(true);
    });
  };

  const cancel = () => {
    active = false;
    cancelScheduled();
  };

  const trigger = ({ animated = false } = {}) => {
    cancelScheduled();
    active = true;
    scrollToEnd({ animated });
    setAtLatest(true);
    scheduleFollowUp();
    timerId = setTimer(() => {
      timerId = null;
      active = false;
    }, windowMs);
  };

  const onContentGrew = () => {
    if (!active) return;
    scheduleFollowUp();
  };

  const onViewableAtLatest = (nearEnd) => {
    if (active && !nearEnd) {
      scheduleFollowUp();
      return;
    }
    setAtLatest(nearEnd);
  };

  return {
    trigger,
    onContentGrew,
    onViewableAtLatest,
    cancel,
    isActive: () => active,
  };
}

/**
 * 系统快速查看比应用内预览合适的文件：应用内只看得了文本和图片，这些交给 Quick Look 直接播放、翻页。
 * 按扩展名认，不先读文件。
 */
const QUICK_LOOK_FIRST_EXTENSIONS = new Set([
  "mp4", "mov", "m4v", "avi", "mkv", "webm", "mpg", "mpeg", "3gp",
  "mp3", "wav", "m4a", "aac", "flac", "aiff", "aif", "ogg",
  "pdf",
  "doc", "docx", "xls", "xlsx", "ppt", "pptx", "key", "pages", "numbers", "rtf",
  "heic", "psd", "tif", "tiff",
]);

export function prefersQuickLook(path) {
  const name = String(path ?? "").split(/[\\/]/).pop() ?? "";
  const dot = name.lastIndexOf(".");
  if (dot <= 0) return false;
  return QUICK_LOOK_FIRST_EXTENSIONS.has(name.slice(dot + 1).toLowerCase());
}

/**
 * 点文件链接要做什么：按住 ⌘（macOS）/ Ctrl（其它系统）是在文件视图里定位；不按是预览——
 * 本机能快速查看的类型直接交给系统，其余在应用内弹窗。
 */
export function fileLinkIntent(link, os) {
  const mods = link?.modifiers ?? {};
  const mac = os === "darwin";
  if (mac ? mods.platform : mods.control) return "reveal";
  if (mac && link?.machine == null && prefersQuickLook(link?.path)) return "quick_look";
  return "preview";
}

/** 文件预览弹窗里正文用的语言：和文件视图一样按扩展名，没有扩展名用文件名。 */
export function previewLanguageForPath(path) {
  const name = String(path ?? "").split(/[\\/]/).pop() ?? "";
  const dot = name.lastIndexOf(".");
  if (dot > 0) return name.slice(dot + 1).toLowerCase();
  return name ? name.toLowerCase() : "text";
}

export function isMarkdownFile(path) {
  const lang = previewLanguageForPath(path);
  return lang === "md" || lang === "markdown";
}

/** 「12.3 MB」：只给人看大概。 */
export function formatBytes(bytes) {
  const units = ["B", "KB", "MB", "GB"];
  let value = Number(bytes) || 0;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  return unit === 0 ? `${value} B` : `${value.toFixed(1)} ${units[unit]}`;
}

/** 下载进度的一行字；还没问到大小时说在准备。`t` 是插件的取词函数。 */
export function formatFetchProgress(progress, t) {
  if (!progress || !(progress.size > 0)) return t("file.fetch_starting");
  return t("file.fetch_progress", {
    done: formatBytes(progress.fetched),
    total: formatBytes(progress.size),
  });
}

// ---- 打开过的对话的尾部缓存（只在内存里，App 重启就没了） ----

/** 每个对话留最后几条：和首帧补的一页一样多。 */
export const CONVERSATION_CACHE_TAIL = 100;
/** 所有缓存加起来的字符数上限（约 16MB），超出丢最久没打开的；单个对话超了只留放得下的最后几条。 */
export const CONVERSATION_CACHE_BUDGET = 16 * 1024 * 1024;

/** 估一条条目多大：把里面的字符串长度加起来（工具输出、内嵌图片都是字符串），比序列化便宜。 */
export function estimateEntrySize(value) {
  if (typeof value === "string") return value.length;
  if (value == null || typeof value !== "object") return 8;
  let size = 8;
  if (Array.isArray(value)) {
    for (const item of value) size += estimateEntrySize(item);
  } else {
    for (const key in value) size += key.length + estimateEntrySize(value[key]);
  }
  return size;
}

/**
 * 记下对话最后几条，下次打开时连上之前先显示。条目只做浅拷贝（数组会被原地改，条目本身不会）。
 * 没有条目就不记，免得把还有用的旧缓存冲掉。
 */
export function cacheConversationTail(
  cache,
  key,
  entries,
  window,
  turnTimings,
  { tail = CONVERSATION_CACHE_TAIL, budget = CONVERSATION_CACHE_BUDGET } = {},
) {
  if (!Array.isArray(entries) || entries.length === 0) return;
  let start = entries.length;
  let size = 0;
  while (start > 0 && entries.length - start < tail) {
    const next = estimateEntrySize(entries[start - 1]);
    if (size + next > budget) break;
    size += next;
    start -= 1;
  }
  cache.delete(key);
  if (start === entries.length) return;
  cache.set(key, {
    entries: entries.slice(start),
    offset: (window?.offset ?? 0) + start,
    turnTimings: Array.isArray(turnTimings) ? turnTimings : [],
    size,
  });
  let total = 0;
  for (const hit of cache.values()) total += hit.size;
  while (total > budget) {
    const oldest = cache.keys().next().value;
    total -= cache.get(oldest).size;
    cache.delete(oldest);
  }
}

/** 取缓存并把它挪到最近用过。 */
export function takeCachedConversation(cache, key) {
  const hit = cache.get(key);
  if (!hit) return null;
  cache.delete(key);
  cache.set(key, hit);
  return hit;
}
