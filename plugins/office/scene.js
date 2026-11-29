// 原创像素画。静态 SVG 仅生成一次，交给 NSH 一等矢量节点缓存；不在帧回调重造家具。
import { roomWidth } from "./layout.js";
const CLOTH = [0x6b9ca5, 0xd29375, 0x8b91c7, 0x91a879, 0xd0aa61, 0xbc84a6];
const color = (value) => `#${value.toString(16).padStart(6, "0")}`;
export function svg(rects, width, height, x = 0, y = 0) {
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="${x} ${y} ${width} ${height}" shape-rendering="crispEdges">${rects.map(([x, y, w, h, fill]) => `<path fill="${color(fill)}" d="M${x} ${y}h${w}v${h}h${-w}z"/>`).join("")}</svg>`;
}
function painter() {
  const rects = [];
  return { rects, rect: (...rect) => rects.push(rect) };
}
function partition(c, x, y, w, h, light) {
  c.rect(x, y, w, h, light ? 0x718c94 : 0x354e57);
  c.rect(x + 1, y + 2, w - 2, h - 2, light ? 0xa2b7ba : 0x59747c);
  c.rect(x, y, w, 2, light ? 0xd6dfd7 : 0x91a7a7);
  c.rect(x + 1, y, w - 2, 1, light ? 0xedeee1 : 0xb6c6bc);
}
export function rearRects(look, light) {
  const c = painter(), wood = light ? 0xb58056 : 0x986e50, edge = light ? 0x805840 : 0x654b3e, cloth = CLOTH[look % 6];
  c.rect(10, 12, 78, 42, light ? 0xc6cbbf : 0x414e4d);
  for (const x of [28, 48, 68]) c.rect(x, 12, 1, 42, light ? 0xbec4b9 : 0x3c4949);
  c.rect(4, 60, 90, 3, light ? 0xb5b19e : 0x252f30);
  partition(c, 4, 4, 90, 8, light); partition(c, 4, 12, 6, 42, light); partition(c, 88, 12, 6, 42, light);
  c.rect(70, 6, 11, 8, edge); c.rect(71, 7, 9, 6, 0xc9aa7d); c.rect(73, 8, 3, 3, 0xefe5bd); c.rect(77, 9, 2, 2, cloth);
  c.rect(27, 29, 3, 15, edge); c.rect(63, 29, 3, 15, edge); c.rect(58, 30, 8, 12, edge);
  c.rect(59, 32, 6, 3, wood); c.rect(61, 33, 2, 1, 0xcebba0);
  c.rect(26, 24, 41, 13, edge); c.rect(26, 23, 41, 11, wood); c.rect(27, 23, 39, 1, 0xd3a474);
  c.rect(39, 26, 14, 2, 0x484b54); c.rect(45, 22, 2, 5, 0x484b54); c.rect(36, 13, 20, 12, 0x343943);
  c.rect(37, 14, 18, 9, 0x606b72); c.rect(38, 30, 15, 3, 0x53545c); c.rect(39, 30, 13, 1, 0xa3a8a9);
  c.rect(60, 26, 3, 4, 0xeee4d0); c.rect(63, 27, 1, 2, 0xeee4d0);
  c.rect(75, 28, 6, 6, 0xb78468); c.rect(76, 24, 4, 6, 0x607f57); c.rect(73, 23, 4, 4, 0x799a68); c.rect(79, 22, 4, 5, 0x92aa77);
  c.rect(32, 61, 28, 5, cloth); c.rect(34, 62, 24, 1, 0xb6c4b6);
  c.rect(6, 73, 23, 8, 0x667d78); c.rect(6, 71, 23, 3, 0x89a49a); c.rect(5, 72, 3, 10, 0x536b66); c.rect(27, 72, 3, 10, 0x536b66);
  c.rect(8, 81, 2, 2, edge); c.rect(25, 81, 2, 2, edge);
  return c.rects;
}
export function frontRects(light) {
  const c = painter(); partition(c, 4, 54, 28, 6, light); partition(c, 60, 54, 34, 6, light); return c.rects;
}
export function floorRects(light) {
  const c = painter(), width = roomWidth(4) / 2;
  const base = light ? 0xe2d5bc : 0x363839, seam = light ? 0xd3c5a9 : 0x2d3032;
  c.rect(0, 0, width, 32, base);
  for (let row = 0; row < 2; row++) {
    const y = row * 16; c.rect(0, y, width, 1, seam);
    for (let col = 0; col < Math.floor(width / 32) + 1; col++) c.rect(col * 32 + (row % 2 ? 16 : 0), y, 1, 16, seam);
  }
  return c.rects;
}
export function wallRects(cols, light) {
  const c = painter(), width = roomWidth(cols) / 2;
  c.rect(0, 0, width, 13, light ? 0xa7b6b1 : 0x4e6263); c.rect(0, 0, width, 2, light ? 0xd8ddd0 : 0x82958f); c.rect(0, 12, width, 2, light ? 0x7c8f8c : 0x283b3f);
  for (let x = 16; x < width - 25; x += 50) {
    c.rect(x, 3, 24, 8, light ? 0x6c878b : 0x293e47); c.rect(x + 1, 4, 22, 6, light ? 0xc3e0de : 0x8dafb7);
    c.rect(x + 2, 4, 5, 1, 0xe3e9d4); c.rect(x + 11, 4, 2, 6, light ? 0x6c878b : 0x293e47); c.rect(x - 1, 10, 26, 2, light ? 0xe0ddc8 : 0x9ba99e);
  }
  return c.rects;
}
let shared;
export function staticAssets() {
  if (!shared) shared = [false, true].map((light) => ({
    rear: Array.from({ length: 6 }, (_, look) => svg(rearRects(look, light), 96, 88)),
    front: svg(frontRects(light), 96, 88), floor: svg(floorRects(light), 464, 32),
    wall: Array.from({ length: 4 }, (_, i) => svg(wallRects(i + 1, light), roomWidth(i + 1) / 2, 14)),
  }));
  return shared;
}

export const FRONT = ["....11111....", "...1111111...", "..111111111..", "..112222211..", "..122222221..", "..122522521..", "...2222222...", "....22222....", "...3333333...", "..333333333..", ".23333333332.", ".22333333322.", "..233333332..", "...3333333...", "...4444444...", "...444.444...", "...444.444...", "...444.444...", "..5555.5555..", "..5555.5555.."];
export const BACK = ["....11111....", "...1111111...", "..111111111..", "..111111111..", "..111111111..", "..111111111..", "...1111111...", "....22222....", "...3333333...", "..333333333..", ".33333333333.", ".33333333333.", "..333333333..", "...3333333...", "...4444444...", "...444.444...", "...444.444...", "...444.444...", "..5555.5555..", "..5555.5555.."];
export const SIDE = ["....11111....", "...1111111...", "..111111111..", "..111122221..", "..111122222..", "..1111225222.", "...1122222...", "....22222....", "....333333...", "...33333333..", "...333333332.", "...333333322.", "...33333332..", "....333333...", "....444444...", "....444444...", "....444444...", "....444444...", "...5555555...", "...5555555..."];
export function compileBody(rows) {
  const rects = [];
  for (let y = 0; y < rows.length; y++) for (let x = 0; x < rows[y].length;) {
    const color = Number(rows[y][x]);
    if (!color) { x++; continue; }
    const leg = y >= 14;
    let end = x + 1;
    while (end < rows[y].length && rows[y][end] === rows[y][x] && !(leg && (end === 6 || end === 7))) end++;
    const previous = rects.find((r) => r.x === x && r.y + r.h === y && r.w === end - x && r.color === color - 1 && r.leg === leg);
    if (previous) previous.h++;
    else rects.push({ x, y, w: end - x, h: 1, color: color - 1, leg });
    x = end;
  }
  return rects;
}
const BODIES = [FRONT, BACK, SIDE].map(compileBody);
const GLYPHS = { approval: [".11.", ".11.", ".11.", ".11.", "....", ".11."], input: ["111.", "..11", "..11", ".11.", "....", ".11."], error: ["11..11", ".1111.", "..11..", ".1111.", "11..11"], completed: [".....1", "....11", "1..11.", "1111..", ".11..."], sleep: ["11111", "...11", "..11.", ".11..", "11...", "11111"] };
export function bodyRects(frame, look, light) {
  const c = painter(), { pose, facing, step } = frame, stride = [0, 1, 0, -1][step % 4], bob = Number(pose === "walk" && step % 2 === 1);
  const offline = pose === "offline";
  const hair = offline ? 0x777b7c : [0x4e3c3a, 0x886248, 0xc49b62, 0x57515e][Number((look >> 4n) % 4n)];
  const skin = offline ? 0xa1a3a0 : [0xe8bb91, 0xc48d69, 0x93634e][Number((look >> 8n) % 3n)];
  const shirt = offline ? 0x7d8587 : CLOTH[Number(look % 6n)];
  const colors = [hair, skin, shirt, offline ? 0x666c72 : 0x3c4554, 0x30333d];
  c.rect(-1, 19, 15, 2, light ? 0xb5ac98 : 0x2b2e31);
  for (const r of BODIES[facing === "south" ? 0 : facing === "north" ? 1 : 2]) {
    const x = facing === "west" ? 13 - r.x - r.w : r.x;
    const leg = pose === "walk" && r.leg ? x < 6 ? stride : -stride : 0;
    c.rect(x + (pose === "error" && frame.animating ? stride : 0), r.y - bob + leg, r.w, r.h, colors[r.color]);
  }
  if (pose === "type") { c.rect(-2, 8 + step % 2, 3, 2, skin); c.rect(12, 9 - step % 2, 3, 2, skin); }
  if (pose === "think") { c.rect(11, 5 + Number(step % 4 > 1), 3, 2, skin); c.rect(12, 7, 2, 4, shirt); }
  if (pose === "walk") { c.rect(-1 + stride, 10 - bob, 2, 3, skin); c.rect(12 - stride, 10 - bob, 2, 3, skin); }
  if (pose === "celebrate") { for (const x of [-2, 13]) { c.rect(x, 5 - Math.abs(stride), 2, 6, shirt); c.rect(x, 3 - Math.abs(stride), 2, 2, skin); } }
  if (pose === "rest") { c.rect(4, 5, 2, 1, 0x594944); c.rect(8, 5, 2, 1, 0x594944); }
  if (pose === "wait" && frame.animating) { c.rect(12, 7 - Math.abs(stride), 2, 4, shirt); c.rect(12, 5 - Math.abs(stride), 2, 2, skin); }
  if (frame.cue) {
    const x = 15, y = -8 - frame.cue_lift;
    const tint = ({ error: 0xb95b58, completed: 0x528369, thought: 0x557d96, sleep: 0x777b8f })[frame.cue] ?? 0xb47b36;
    c.rect(x, y, 13, 11, 0xede5d3); c.rect(x, y + 11, 3, 2, 0xede5d3);
    if (frame.cue === "thought") for (let i = 0; i < (frame.animating ? 1 + Math.floor(step / 2) % 3 : 3); i++) c.rect(x + 2 + i * 3, y + 5, 2, 2, tint);
    else (GLYPHS[frame.cue] ?? []).forEach((row, dy) => [...row].forEach((bit, dx) => { if (bit === "1") c.rect(x + (frame.cue === "approval" || frame.cue === "input" || frame.cue === "sleep" ? 4 : 3) + dx, y + (frame.cue === "completed" ? 3 : 2) + dy, 1, 1, tint); }));
  }
  return c.rects;
}
// 有限 LRU：1000 个对话不会留 1000 份动画图；位置走原生布局，不进图形缓存键。
export class SpriteCache {
  constructor(limit = 256) { this.limit = limit; this.items = new Map(); }
  get(frame, look, light) {
    const palette = [Number(look % 6n), Number((look >> 4n) % 4n), Number((look >> 8n) % 3n)];
    const key = [light, ...palette, frame.pose, frame.facing, frame.step, frame.cue, frame.cue_lift, frame.animating].join("/");
    let markup = this.items.get(key);
    if (!markup) markup = svg(bodyRects(frame, look, light), 40, 38, -4, -14);
    this.items.delete(key); this.items.set(key, markup);
    if (this.items.size > this.limit) this.items.delete(this.items.keys().next().value);
    return markup;
  }
}
export const monitor = Array.from({ length: 3 }, (_, step) => {
  const c = painter(); c.rect(37, 14, 18, 9, 0x91bbc0);
  for (let line = 0; line < 3; line++) c.rect(39, 16 + line * 2, 5 + (step + line) % 3 * 3, 1, 0xd0e5d9);
  return svg(c.rects, 96, 88);
});
