import { describe, expect, test } from "bun:test";
import { buildRooms, sessionTarget } from "../model.js";
import { buildRows, visibleRows, columns, anchorAt, restoreAnchor } from "../layout.js";
import { Cast } from "../actors.js";

const classify = (s) => s.runtime && s.turn_events
  ? ({ thinking: "running", executing_tool: "running", awaiting_approval: "needs_you", waiting_for_user: "needs_you", failed: "needs_you" }[s.phase] ?? "idle")
  : null;
const state = (id, phase, extra = {}) => ({ id, phase, runtime: true, turn_events: true, phase_since: 1, ...extra });
const conv = (id, agent = "codex") => ({ id, acp: { sid: `acp-${id}`, agent, cwd: "/workspace/app" }, terminals: [] });
const fact = (c) => ({ id: c.id, name: `Session ${c.id}`, agent: { id: c.acp?.agent ?? "crush", label: c.acp?.agent ?? "Crush", icon: "icons/agent.svg" }, status: "idle", cwd: "/workspace/app", placement: { kind: "project", root: "/workspace" } });
function machine(conversations, states = [], extra = {}) {
  return { machine: null, name: "Local", unavailable: null, directory: { conversations }, facts: conversations.map(fact), states, ...extra };
}
const project = (m) => buildRooms([m], { classify, untitled: "Untitled", terminal: "Terminal", ungrouped: "Workspace" });

describe("upstream SDK projection", () => {
  test("uses runtime facts and retains unknown providers and terminal-only agents", () => {
    const entries = ["claude", "codex", "copilot", "cursor", "antigravity", "opencode", "kiro", "pi", "omp", "grok", "custom-acp"].map((a) => conv(a, a));
    entries.push({ id: "terminal", terminals: [{ id: "term", cwd: "/workspace/app" }] });
    const room = project(machine(entries))[0];
    expect(room.workers).toHaveLength(entries.length);
    expect(room.workers.at(-1).provider).toBe("Crush");
    expect(room.workers[10].provider).toBe("custom-acp");
  });
  test("automation and archived conversations never become clickable workstations", () => {
    const entries = [conv("live"), { ...conv("old"), archived_at: "now" }, conv("auto")];
    const m = machine(entries);
    m.facts[2].automation = true;
    expect(project(m).flatMap((r) => r.workers).map((w) => w.conversation)).toEqual(["live"]);
  });
  test.each([["thinking", "thinking"], ["executing_tool", "executing"], ["awaiting_approval", "approval"], ["waiting_for_user", "input"], ["failed", "failed"], ["succeeded", "idle"]])("maps %s using the shared status classifier", (phase, activity) => {
    expect(project(machine([conv("a")], [state("acp-a", phase)]))[0].workers[0].activity).toBe(activity);
  });
  test("stale, ended and unverified states cannot masquerade as working or completed", () => {
    for (const extra of [{ runtime: false }, { turn_events: false }]) {
      const w = project(machine([conv("a")], [state("acp-a", "succeeded", extra)]))[0].workers[0];
      expect(w.activity).toBe("idle");
      expect(w.completed).toBe(false);
    }
    expect(project(machine([conv("a")], [state("acp-a", "thinking", { runtime: false })]))[0].workers[0].activity).toBe("idle");
  });
  test("split terminal attention wins and provider labels are retained", () => {
    const c = { id: "t", terminals: [{ id: "t1" }, { id: "t2" }] };
    const w = project(machine([c], [state("t1", "thinking", { provider: "codex" }), state("t2", "awaiting_approval", { provider: "crush" })]))[0].workers[0];
    expect(w.activity).toBe("approval");
    expect(w.provider).toContain("crush");
    expect(w.provider).toContain("codex");
  });
  test("disconnect freezes offline, and targets preserve machine and conversation identity", () => {
    const m = machine([conv("a")], [state("acp-a", "thinking")], { machine: "remote", unavailable: "Disconnected" });
    const r = project(m)[0];
    expect(r.workers[0].activity).toBe("offline");
    expect(sessionTarget(r, r.workers[0])).toEqual({ view: "smelt.sessions/session", args: { machine: "remote", conversation_id: "a" } });
    expect(project({ ...m, unavailable: null, online: false })[0].workers[0].activity).toBe("offline");
  });
});

describe("visible workstation rows", () => {
  test("100 and 1000 conversations mount a bounded number of workers and reach the final session", () => {
    for (const count of [100, 1000]) {
      const rooms = [{ key: "r", workers: Array.from({ length: count }, (_, i) => ({ key: `w${i}` })) }];
      for (const width of [380, 1080]) {
        const rows = buildRows(rooms, columns(width), 16);
        const front = visibleRows(rows, 0, 800);
        expect(front.items.flatMap((r) => r.workers ?? []).length).toBeLessThanOrEqual(24);
        const bottom = visibleRows(rows, rows.at(-1).bottom - 800, 800);
        expect(bottom.items.at(-1).workers.at(-1).key).toBe(`w${count - 1}`);
      }
    }
  });
  test("resize and font changes retain the logical worker anchor", () => {
    const rooms = [{ key: "r", workers: Array.from({ length: 100 }, (_, i) => ({ key: `w${i}` })) }];
    const old = buildRows(rooms, 4, 16);
    const anchor = anchorAt(old, old[10].top + 10);
    const next = buildRows(rooms, 1, 24);
    const offset = restoreAnchor(next, anchor);
    expect(anchorAt(next, offset).worker).toBe(anchor.worker);
  });
});

describe("event driven actors", () => {
  const rooms = (activity, completed = false) => [{ workers: [{ key: "a", activity, completed }] }];
  test("entry, work, authoritative completion and rest preserve the old animation sequence", () => {
    const cast = new Cast();
    cast.sync(rooms("executing"), 0);
    expect(cast.frame("a", 0, true).pose).toBe("walk");
    expect(cast.frame("a", 3000, true).pose).toBe("type");
    cast.sync(rooms("idle", true), 3000);
    expect(cast.frame("a", 3000, true).pose).toBe("celebrate");
    expect(cast.frame("a", 4000, true).pose).toBe("walk");
    expect(cast.frame("a", 7000, true)).toEqual(cast.frame("a", 60000, true));
    expect(cast.frame("a", 7000, true).animating).toBe(false);
  });
  test("interruption starts at the current position, offline freezes and archive removes actors", () => {
    const cast = new Cast();
    cast.sync(rooms("executing"), 0);
    const position = cast.frame("a", 500, true).position;
    cast.sync(rooms("approval"), 500);
    expect(cast.frame("a", 500, true).position).toEqual(position);
    cast.sync(rooms("offline"), 500);
    expect(cast.frame("a", 500, true)).toEqual(cast.frame("a", 10000, true));
    cast.sync([], 600);
    expect(cast.size).toBe(0);
  });
  test("no success cue on unverified idle and no animation when motion is disabled", () => {
    const cast = new Cast();
    cast.sync(rooms("executing"), 0);
    cast.sync(rooms("idle"), 3000);
    expect(cast.frame("a", 3000, true).pose).not.toBe("celebrate");
    expect(cast.frame("a", 3000, false).animating).toBe(false);
  });
});
