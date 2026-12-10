const BY_STATUS = ["NeedsYou", "Running", "Idle"];
const BY_TIME = ["Today", "Yesterday", "Week", "Earlier"];

const LABEL = {
  NeedsYou: "bucket.needs_you",
  Running: "bucket.running",
  Idle: "bucket.idle",
  Today: "bucket.today",
  Yesterday: "bucket.yesterday",
  Week: "bucket.week",
  Earlier: "bucket.earlier",
};

export function bucket_label(bucket, t) {
  return t(LABEL[bucket]);
}

const OF_STATUS = { needs_you: "NeedsYou", running: "Running", idle: "Idle" };

// 用 UTC 日历日算天数，避免跨夏令时 23/25 小时日导致偏移。
function day_number(date) {
  return Math.round(Date.UTC(date.getFullYear(), date.getMonth(), date.getDate()) / 86_400_000);
}

export function bucket_of_time(at, now) {
  const date = new Date(at * 1000);
  if (!Number.isFinite(at) || Number.isNaN(date.getTime())) return "Earlier";
  const days = day_number(now) - day_number(date);
  if (days <= 0) return "Today";
  if (days === 1) return "Yesterday";
  if (days <= 6) return "Week";
  return "Earlier";
}

/** @returns {[string, number[]][]} */
export function buckets(grouping, rows, now) {
  let ixs = rows.map((_, ix) => ix);
  let order;
  let of;
  if (grouping === "status") {
    order = BY_STATUS;
    of = rows.map(([status]) => OF_STATUS[status]);
  } else if (grouping === "last_updated") {
    ixs = [...ixs].sort((a, b) => rows[b][1] - rows[a][1]);
    order = BY_TIME;
    of = rows.map(([, at]) => bucket_of_time(at, now));
  } else {
    return [];
  }
  return order
    .map((bucket) => /** @type {[string, number[]]} */ ([bucket, ixs.filter((ix) => of[ix] === bucket)]))
    .filter(([, members]) => members.length > 0);
}
