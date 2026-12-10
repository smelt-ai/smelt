export const RECHECK_AFTER = 5 * 60 * 1000;
// 检查和关闭工作树会 fetch 各仓库远端，慢网络下预留较长超时。
export const WORKSET_GIT_TIMEOUT = 30 * 60 * 1000;

export function workset_key(machine, id) {
  return JSON.stringify([machine ?? null, id]);
}

export function merge_summary(check) {
  const result = check?.last?.result;
  return result ? merge_of_result(result) : "unknown";
}

export function merge_of_result(result) {
  const blocked = result.repositories.some(
    (repository) => repository.dirty || repository.merge === "unmerged",
  );
  if (blocked) return "pending";
  if (result.repositories.some((repository) => repository.merge === "unconfirmed")) return "unconfirmed";
  return "merged";
}

export function describe(result, t) {
  const lines = result.repositories.map((repository) => {
    let state;
    if (repository.dirty) state = t("workset.dirty");
    else if (repository.merge === "unmerged") state = t("workset.unmerged");
    else if (repository.merge === "unconfirmed") state = t("workset.unconfirmed");
    else state = t("workset.merged");
    return t("workset.repository_state", { name: repository.name, state });
  });
  if ((result.refresh_failures?.length ?? 0) > 0) lines.push(t("workset.refresh_failed"));
  return lines;
}

export function due_checks(present, checks, stale, now) {
  return present.filter(({ machine, id }) => {
    const check = checks.get(workset_key(machine, id));
    if (!check) return true;
    if (check.running) return false;
    if (!check.last) return true;
    return stale && now - check.last.at >= RECHECK_AFTER;
  });
}
