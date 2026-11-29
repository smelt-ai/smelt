import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import golden from "./scene-golden.json";
import { BACK, FRONT, SIDE, bodyRects, compileBody, floorRects, frontRects, rearRects, SpriteCache, staticAssets, wallRects } from "../scene.js";

function pixels(rects, width, height) {
  const data = new Uint32Array(width * height);
  for (const [x, y, w, h, color] of rects) for (let yy = Math.max(0, y); yy < Math.min(height, y + h); yy++) for (let xx = Math.max(0, x); xx < Math.min(width, x + w); xx++) data[yy * width + xx] = (color * 256 + 255) >>> 0;
  return new Uint8Array(data.buffer);
}

// 基准由迁移前 Rust painter 生成，验证迁移没有改掉家具、隔断、门口和配色。
test("all 24 static scene layers are pixel-identical to the original Rust painter", () => {
  for (const [key, reference] of Object.entries(golden)) {
    const [kind, theme, look] = key.split("-");
    const light = theme === "1";
    const rects = kind === "rear" ? rearRects(Number(look), light) : kind === "front" ? frontRects(light) : kind === "floor" ? floorRects(light) : wallRects(Number(look), light);
    const actual = createHash("sha256").update(pixels(rects, reference.width, reference.height)).digest("hex");
    expect(actual).toBe(reference.sha256);
  }
});
test("static assets are shared and bounded independently of conversation count", () => {
  const assets = staticAssets();
  expect(staticAssets()).toBe(assets);
  expect(assets.flatMap((a) => [...a.rear, a.front, a.floor, ...a.wall])).toHaveLength(24);
  expect(assets[0].rear[0]).not.toBe(assets[1].rear[0]);
});
test("merged sprite rectangles preserve every source pixel and mirrored walking legs", () => {
  for (const facing of ["north", "south", "east", "west"]) for (let step = 0; step < 4; step++) {
    const rows = facing === "south" ? FRONT : facing === "north" ? BACK : SIDE;
    const merged = compileBody(rows);
    expect(merged.length).toBeLessThan(50);
    const colors = [0x4e3c3a, 0xe8bb91, 0x6b9ca5, 0x3c4554, 0x30333d];
    const stride = [0, 1, 0, -1][step], bob = Number(step % 2 === 1);
    const naive = [];
    rows.forEach((row, y) => [...row].forEach((bit, dx) => {
      if (bit === ".") return;
      const x = facing === "west" ? 12 - dx : dx;
      naive.push([x + 8, y - bob + (y >= 14 ? x < 6 ? stride : -stride : 0) + 2, 1, 1, colors[Number(bit) - 1]]);
    }));
    const optimized = merged.map((r) => {
      const x = facing === "west" ? 13 - r.x - r.w : r.x;
      return [x + 8, r.y - bob + (r.leg ? x < 6 ? stride : -stride : 0) + 2, r.w, r.h, colors[r.color]];
    });
    expect(pixels(optimized, 32, 28)).toEqual(pixels(naive, 32, 28));
  }
});
test("sprite cache is bounded, keeps a moving actor's position out of its key, and grays offline", () => {
  const cache = new SpriteCache(24);
  const frame = { pose: "think", facing: "north", step: 0, cue: "thought", cue_lift: 0, animating: true, position: { x: 0, y: 0 } };
  expect(cache.get(frame, 0n, false)).toBe(cache.get({ ...frame, position: { x: 50, y: 50 } }, 0n, false));
  for (let i = 0; i < 1000; i++) cache.get({ ...frame, step: i % 8 }, BigInt(i), Boolean(i % 2));
  expect(cache.items.size).toBe(24);
  const offline = bodyRects({ ...frame, pose: "offline", cue: null }, 0n, false);
  expect(offline.some((r) => r[4] === 0x7d8587)).toBe(true);
});
