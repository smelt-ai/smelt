export const WIDTH = 192, HEIGHT = 176;
export const WORK = { x: 40, y: 35 }, WAIT = { x: 46, y: 41 }, REST = { x: 12, y: 59 }, ENTRANCE = { x: 76, y: 65 };
export const columns = (width) => Math.min(4, Math.max(1, Math.floor((width - 16) / 228)));
export const roomWidth = (count) => Math.min(4, Math.max(1, count)) * 228 + 16;

// 目录、列数或字号变时计算；每帧只读原生 List 提供的可见行。
export function buildRows(rooms, cols, rem = 16) {
  const rows = [];
  let top = 0;
  for (const room of rooms) {
    if (!room.workers.length) continue;
    const headerHeight = Math.max(44, rem * 2.75);
    rows.push({ key: `${room.key}/header`, room, kind: "header", top, height: headerHeight, bottom: top + headerHeight });
    top += headerHeight;
    for (let start = 0; start < room.workers.length; start += Math.max(1, cols)) {
      const height = HEIGHT + rem * 3.25 + (start === 0 ? 28 : 8) + 12;
      const workers = room.workers.slice(start, start + Math.max(1, cols));
      rows.push({ key: workers[0].key, room, kind: "workers", workers, first: start === 0, last: start + cols >= room.workers.length, top, height, bottom: top + height });
      top += height;
    }
  }
  return rows;
}

export function visibleRows(rows, offset, height) {
  const start = Math.max(0, offset), end = start + Math.max(0, height);
  return { items: rows.filter((row) => row.bottom > start && row.top < end) };
}
export function anchorAt(rows, offset) {
  const row = rows.find((r) => r.bottom > offset) ?? rows.at(-1);
  return row ? { key: row.key, worker: row.workers?.[0]?.key, offset: Math.max(0, offset - row.top) } : null;
}
export function restoreAnchor(rows, anchor) {
  const row = rows.find((r) => r.key === anchor?.key || (anchor?.worker && r.workers?.some((w) => w.key === anchor.worker)));
  return row ? row.top + Math.min(anchor.offset, row.height - 1) : 0;
}
