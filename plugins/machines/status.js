import {
  AGENT_ACCESS,
  EDIT_RELAY,
  INBOUND,
  RECONNECT,
  REMOVE,
  RENAME,
  UPGRADE,
} from "./contract.js";

export function link_summary(link, t) {
  const route = link?.route;
  if (route?.kind === "direct") {
    return t("link.direct", { ms: link.rtt_ms });
  }
  if (route?.kind === "relay") {
    return t("link.relay", { relay: route.relay, ms: link.rtt_ms });
  }
  return `${link.rtt_ms}ms`;
}

/** @returns {{ text: string, tone: "muted" | "ok" | "warning" | "bad" }} */
export function machine_status(connection, t) {
  const st = connection?.state;
  switch (st?.state) {
    case "connecting":
      return { text: t("machine.connecting"), tone: "muted" };
    case "online": {
      let line = st.platform
        ? `${t("online")} · ${st.version} · ${st.platform}`
        : `${t("online")} · ${st.version}`;
      let tone = "muted";
      if (connection.link) {
        line = `${line} · ${link_summary(connection.link, t)}`;
        if (connection.link.slow) {
          tone = "warning";
        }
      }
      return { text: line, tone };
    }
    case "offline":
      return { text: t("machine.offline", { error: st.error }), tone: "muted" };
    case "incompatible":
      return { text: t("machine.incompatible", { detail: st.detail }), tone: "muted" };
    case "upgrading":
      return { text: t("machine.upgrading", { progress: st.progress }), tone: "muted" };
    default:
      return { text: "", tone: "muted" };
  }
}

export function needs_attention(connections) {
  if (!connections) return false;
  if (connections.load_error != null) return true;
  const remotes = Array.isArray(connections.remotes) ? connections.remotes : [];
  return remotes.some((connection) => {
    const kind = connection?.state?.state;
    if (kind === "offline" || kind === "incompatible") return true;
    if (kind === "online") return Boolean(connection?.link?.slow);
    return false;
  });
}

export function short_id(id) {
  const chars = Array.from(String(id ?? ""));
  if (chars.length <= 16) return chars.join("");
  return `${chars.slice(0, 8).join("")}…${chars.slice(chars.length - 8).join("")}`;
}

/** @returns {{ text: string, tone: "muted" | "ok" | "warning" | "bad" }} */
export function access_status(state, t) {
  switch (state?.state) {
    case "starting":
      return { text: t("access.starting"), tone: "muted" };
    case "running":
      return {
        text: t("access.running", {
          relay: state.relay ?? t("access.public_relay"),
          id: short_id(state.endpoint_id),
        }),
        tone: "ok",
      };
    case "failed":
      return { text: t("access.failed", { error: state.error }), tone: "bad" };
    case "off":
    default:
      return { text: t("access.off"), tone: "muted" };
  }
}

export function last_seen_text(device, nowMs, t) {
  if (device?.connected) return t("online");
  const at = device?.last_seen_at_ms;
  if (at == null) return t("seen.never");
  const secs = Math.floor(Math.max(0, nowMs - at) / 1000);
  if (secs < 3600) {
    const mins = Math.max(1, Math.floor(secs / 60));
    return mins === 1 ? t("seen.minutes.one") : t("seen.minutes.other", { count: mins });
  }
  if (secs < 86_400) {
    const hours = Math.floor(secs / 3600);
    return hours === 1 ? t("seen.hours.one") : t("seen.hours.other", { count: hours });
  }
  const days = Math.floor(secs / 86_400);
  return days === 1 ? t("seen.days.one") : t("seen.days.other", { count: days });
}

export function machine_menu_items(connections, textFn) {
  const remotes = Array.isArray(connections?.remotes) ? connections.remotes : [];
  const items = [];
  for (const conn of remotes) {
    const make = (labelKey, icon, command) => ({
      label: textFn(labelKey),
      icon,
      machine: conn.machine,
      command,
      args: null,
    });
    if (conn.can_reconnect) {
      items.push(make("menu.reconnect", "icons/refresh.svg", RECONNECT));
    }
    if (conn.can_upgrade) {
      items.push(make("menu.upgrade", "icons/arrow-up.svg", UPGRADE));
    }
    // null 表示尚未迁移到本机运行时的旧直连机器，不提供此开关。
    if (typeof conn.agent_access === "boolean") {
      const key = conn.agent_access ? "menu.disallow_agents" : "menu.allow_agents";
      items.push(make(key, "icons/bot.svg", AGENT_ACCESS));
    }
    if (typeof conn.inbound === "boolean") {
      const key = conn.inbound ? "menu.disallow_inbound" : "menu.allow_inbound";
      items.push(make(key, "icons/arrow-down.svg", INBOUND));
    }
    items.push(make("menu.rename", "icons/square-pen.svg", RENAME));
    items.push(make("menu.relay", "icons/globe.svg", EDIT_RELAY));
    items.push(make("menu.remove", "icons/trash.svg", REMOVE));
  }
  return items;
}
