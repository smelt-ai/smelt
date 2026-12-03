import { WORK, WAIT, REST, ENTRANCE } from "./layout.js";
import { running } from "./model.js";
const destination = (activity) => running(activity) ? WORK : ["approval", "input", "failed"].includes(activity) ? WAIT : REST;
const distance = (a, b) => Math.abs(a.x - b.x) + Math.abs(a.y - b.y);
const same = (a, b) => a.x === b.x && a.y === b.y;

export function route(from, to) {
  const points = same(from, to) ? [to, to, to, to] : from.x === to.x ? [from, from, to, to] : [from, { x: from.x, y: 65 }, { x: to.x, y: 65 }, to];
  return { points, duration: points.slice(1).reduce((n, p, i) => n + distance(points[i], p), 0) / 36 * 1000 };
}
function travel(path, elapsed) {
  let remaining = Math.max(0, elapsed) * 36 / 1000;
  for (let i = 1; i < path.points.length; i++) {
    const from = path.points[i - 1], to = path.points[i], length = distance(from, to);
    if (!length) continue;
    if (remaining < length) {
      const t = remaining / length;
      return { position: { x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t }, facing: to.x > from.x ? "east" : to.x < from.x ? "west" : to.y > from.y ? "south" : "north" };
    }
    remaining -= length;
  }
  return { position: path.points.at(-1), facing: "south" };
}
function settled(activity, position) {
  const [pose, cue] = ({ thinking: ["think", "thought"], executing: ["type", null], approval: ["wait", "approval"], input: ["wait", "input"], failed: ["error", "error"], idle: ["rest", "sleep"], offline: ["offline", null] })[activity];
  return { position, facing: running(activity) ? "north" : "south", pose, cue, step: 0, cue_lift: 0, animating: false };
}
export const settledFrame = (activity) => settled(activity, destination(activity));
export class Actor {
  constructor(activity, now) {
    this.activity = activity;
    this.changed = now;
    this.celebrate = false;
    this.route = route(activity === "offline" ? destination(activity) : ENTRANCE, destination(activity));
  }
  update(activity, completed, now) {
    if (activity === this.activity) return;
    const from = this.sample(now, true).position;
    this.celebrate = running(this.activity) && activity === "idle" && completed;
    this.activity = activity;
    this.route = route(from, activity === "offline" ? from : destination(activity));
    this.changed = now;
  }
  sample(now, animate) {
    const frame = settled(this.activity, this.route.points.at(-1));
    if (!animate || this.activity === "offline") return frame;
    const elapsed = Math.max(0, now - this.changed), pause = this.celebrate ? 650 : 0;
    frame.step = Math.floor(elapsed * .008) % 8;
    if (elapsed < pause) return { ...frame, position: this.route.points[0], pose: "celebrate", cue: "completed", cue_lift: Math.round(elapsed * .005), animating: true };
    const moving = elapsed - pause;
    if (moving < this.route.duration) return { ...frame, ...travel(this.route, moving), pose: "walk", cue: null, animating: true };
    const since = moving - this.route.duration;
    frame.animating = running(this.activity) || since < 900;
    if (["approval", "input", "failed"].includes(this.activity) && since < 900) frame.cue_lift = Math.round(2 * Math.abs(Math.sin(since * .01)) * (1 - since / 900));
    if (!frame.animating) frame.step = 0;
    return frame;
  }
}
export class Cast {
  constructor() { this.actors = new Map(); }
  get size() { return this.actors.size; }
  sync(rooms, now) {
    const current = new Set();
    for (const room of rooms) for (const worker of room.workers) {
      current.add(worker.key);
      if (!this.actors.has(worker.key)) this.actors.set(worker.key, new Actor(worker.activity, now));
      else this.actors.get(worker.key).update(worker.activity, worker.completed, now);
    }
    for (const key of this.actors.keys()) if (!current.has(key)) this.actors.delete(key);
  }
  frame(key, now, animate) { return this.actors.get(key)?.sample(now, animate) ?? null; }
}
