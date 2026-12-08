import { NAV, SETTINGS_VIEW } from "./contract.js";

export const SETTINGS = "smelt.app/settings";
export const NEW_CONVERSATION = "smelt.agents/new-conversation";
const OUTLET = "smelt/outlet";
// 宿主视图表按异步登记顺序排列，这里显式固定内置入口顺序，避免每次启动次序漂移。
const LEADING = ["smelt.agents/main", "smelt.automations/main", "smelt.capabilities/main"];

const AFFECTS = new Set([
  "views_changed",
  "laid_out_views_changed",
  "pages_changed",
  "commands_changed",
  "view_badges_changed",
  "shown_views_changed",
  "locale_changed",
]);

export function affects_launcher(event) {
  return AFFECTS.has(event.type);
}

export function launchable(id, settings, instances, indexes) {
  return !settings && !instances && id !== OUTLET && id !== NAV && id !== SETTINGS_VIEW && !indexes.has(id);
}

export function nav_state(host) {
  const indexes = new Set(
    host
      .pages()
      .map((page) => page.index)
      .filter((index) => index != null),
  );
  return {
    new_conversation: host.command(NEW_CONVERSATION)?.title ?? null,
    entries: host
      .views()
      .filter(
        (view) =>
          launchable(view.id, view.settings != null, view.instances, indexes) && !host.view_laid_out(view.id),
      )
      .sort(by_nav_order)
      .map((view) => ({
        id: view.id,
        title: view.title,
        icon: view.icon,
        attention: host.view_badge(view.id) != null,
        shown: host.view_shown(view.id),
      })),
  };
}

function by_nav_order(a, b) {
  const rank = (id) => {
    const at = LEADING.indexOf(id);
    return at < 0 ? LEADING.length : at;
  };
  return rank(a.id) - rank(b.id) || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
}

export function settings_state(host) {
  return {
    available: host.command(SETTINGS) != null,
    attention: host.views().some((view) => view.settings != null && host.view_badge(view.id) != null),
  };
}

export function same_state(a, b) {
  return JSON.stringify(a) === JSON.stringify(b);
}

