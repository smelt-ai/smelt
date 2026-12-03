import { describe, expect, test } from "bun:test";
import {
  activeMentionPrefix,
  applyMentionSuggestion,
  formatShortTime,
  linkableConversations,
  normalizeAlias,
  hopLimitedAliases,
  sortGroups,
  suggestAliasFromTitle,
  upsertMessages,
} from "../model.js";

describe("aliases", () => {
  test("normalize like the runtime", () => {
    expect(normalizeAlias(" @Coder_1 ")).toEqual({ ok: true, value: "coder_1" });
    expect(normalizeAlias("")).toEqual({ ok: false, code: "length" });
    expect(normalizeAlias("a".repeat(33))).toEqual({ ok: false, code: "length" });
    expect(normalizeAlias("-x")).toEqual({ ok: false, code: "format" });
    expect(normalizeAlias("中文")).toEqual({ ok: false, code: "format" });
    expect(normalizeAlias("all")).toEqual({ ok: false, code: "reserved", value: "all" });
  });

  test("suggest from a title or leave it to the user", () => {
    expect(suggestAliasFromTitle("Code Review Bot")).toBe("code-review-bot");
    expect(suggestAliasFromTitle("修登录")).toBe("");
    expect(suggestAliasFromTitle("All")).toBe("");
  });
});

describe("mention completion", () => {
  test("finds the @ being typed and completes it", () => {
    expect(activeMentionPrefix("hi @co")).toBe("co");
    expect(activeMentionPrefix("@")).toBe("");
    expect(activeMentionPrefix("mail a@b")).toBeNull();
    expect(applyMentionSuggestion("hi @co", "coder")).toBe("hi @coder ");
  });
});

describe("messages", () => {
  test("upsert replaces by id and keeps seq order", () => {
    const a = { id: "a", seq: 1, mentions: [{ status: "queued" }] };
    const b = { id: "b", seq: 2, mentions: [] };
    const aDelivered = { ...a, mentions: [{ status: "delivered" }] };
    const merged = upsertMessages([b, a], [aDelivered, { id: "c", seq: 0 }]);
    expect(merged.map((m) => m.id)).toEqual(["c", "a", "b"]);
    expect(merged[1].mentions[0].status).toBe("delivered");
    expect(upsertMessages([a], [null, {}])).toEqual([a]);
  });

  test("hop-limited aliases only count since the user last spoke", () => {
    const skipped = (alias) => ({ alias, status: "skipped", reason: "hop_limit" });
    const messages = [
      { id: "m1", sender_member_id: "a", mentions: [skipped("old")] },
      { id: "m2", sender_member_id: null, mentions: [] },
      { id: "m3", sender_member_id: "a", mentions: [skipped("coder"), { alias: "lead", status: "queued" }] },
      { id: "m4", sender_member_id: "b", mentions: [skipped("coder"), { alias: "x", status: "skipped", reason: "member_removed" }] },
      { id: "m5", sender_member_id: "b", mentions: [skipped("lead")] },
    ];
    expect(hopLimitedAliases(messages)).toEqual(["coder", "lead"]);
    expect(hopLimitedAliases([...messages, { id: "m6", sender_member_id: null, mentions: [] }])).toEqual([]);
  });
});

describe("groups", () => {
  test("most recent activity first", () => {
    const sorted = sortGroups([
      { id: "old", updated_at_ms: 10, last_message_at_ms: 20 },
      { id: "chatty", updated_at_ms: 5, last_message_at_ms: 50 },
      { id: "edited", updated_at_ms: 40 },
    ]);
    expect(sorted.map((g) => g.id)).toEqual(["chatty", "edited", "old"]);
  });

  test("linkable conversations skip members, archived and terminals", () => {
    const directory = {
      conversations: [
        { acp: { sid: "acp-1", session_title: "修登录", agent: "codex" } },
        { custom_title: "评审", acp: { sid: "acp-2", agent: "claude" } },
        { acp: { sid: "acp-3", agent: "pi" }, archived_at: 1 },
        { terminals: [{ id: "term-1" }] },
      ],
    };
    expect(linkableConversations(directory, new Set(["acp-2"]))).toEqual([
      { session_id: "acp-1", title: "修登录", agent: "codex" },
    ]);
  });
});

test("short time shows the date when it isn't today", () => {
  const now = new Date(2026, 10, 27, 18, 0).getTime();
  expect(formatShortTime(new Date(2026, 10, 27, 9, 5).getTime(), now)).toBe("09:05");
  expect(formatShortTime(new Date(2026, 10, 26, 23, 59).getTime(), now)).toBe("11/26 23:59");
  expect(formatShortTime(0, now)).toBe("");
});
