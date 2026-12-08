import { reordered } from "./sidebar.js";

// 时长须与 SmeltWash / SmeltGlowIcon 一致；播完后须从状态清除，否则行折叠再展开会用同一 serial 重播。
export const WASH_END = 1100;
export const GLOW = 2000;

export class ListMotion {
  constructor(sidebar) {
    this.order = sidebar.flip_order();
    this.generation = 0;
    this.dropped = null;
    this.landing = null;
    this.arrival = null;
    this.located = null;
    this.running = sidebar.running();
    this.glows = new Map();
    this.serial = 0;
  }

  drop_at(key, top) {
    this.dropped = { key, top };
  }

  track(sidebar, now) {
    const order = sidebar.flip_order();
    const dropped = this.dropped;
    this.dropped = null;
    if (reordered(this.order, order)) {
      this.generation += 1;
      this.landing = dropped;
    }
    this.order = order;
    const running = sidebar.running();
    for (const key of running) {
      if (!this.running.has(key)) this.glows.set(key, { serial: this.next(), at: now });
    }
    for (const key of [...this.glows.keys()]) if (!running.has(key)) this.glows.delete(key);
    this.running = running;
    this.expire(now);
  }

  arrive(key, now) {
    this.arrival = { key, serial: this.next(), at: now };
  }

  locate(key, now) {
    this.located = { key, serial: this.next(), at: now };
  }

  expire(now) {
    if (this.arrival && now - this.arrival.at >= WASH_END) this.arrival = null;
    if (this.located && now - this.located.at >= WASH_END) this.located = null;
    for (const [key, glow] of [...this.glows]) if (now - glow.at >= GLOW) this.glows.delete(key);
  }

  landing_top(key) {
    return this.landing?.key === key ? this.landing.top : undefined;
  }

  arrival_serial(key) {
    return this.arrival?.key === key ? this.arrival.serial : null;
  }

  wash_serial(key) {
    if (this.located?.key === key) return this.located.serial;
    return this.arrival_serial(key);
  }

  glow_serial(key) {
    return this.glows.get(key)?.serial ?? null;
  }

  next() {
    this.serial += 1;
    return this.serial;
  }
}
