export function link(machine, connection, t) {
  if (connection) return remote_link(connection.state, connection.link, t);
  if (machine.unavailable != null) {
    return {
      light: "down",
      detail: t("machine.offline_detail", { reason: machine.unavailable }),
      unavailable: t("machine.offline"),
    };
  }
  return { light: "good", detail: t("machine.online"), unavailable: null };
}

export function remote_link(state, link, t) {
  let light;
  let unavailable = null;
  let detail;
  switch (state.state) {
    case "online":
      light = link?.slow ? "degraded" : "good";
      if (!link) detail = t("machine.online");
      else if (link.route.kind === "other") detail = t("machine.online_rtt", { rtt: link.rtt_ms });
      else detail = link_summary(link, t);
      break;
    case "connecting":
      light = "degraded";
      unavailable = t("machine.offline");
      detail = t("machine.connecting");
      break;
    case "upgrading":
      light = "degraded";
      unavailable = t("machine.upgrading");
      detail = state.progress;
      break;
    case "offline":
      light = "down";
      unavailable = t("machine.offline");
      detail = t("machine.offline_detail", { reason: state.error });
      break;
    case "incompatible": {
      light = "down";
      unavailable = t("machine.incompatible");
      detail = t("machine.incompatible_detail", { version: state.version });
      if (link) detail += ` · ${link_summary(link, t)}`;
      if (state.detail) detail += `\n${state.detail}`;
      break;
    }
  }
  return { light, detail, unavailable };
}

function link_summary(link, t) {
  switch (link.route.kind) {
    case "direct":
      return t("machine.direct", { rtt: link.rtt_ms });
    case "relay":
      return t("machine.relay", { relay: link.route.relay, rtt: link.rtt_ms });
    default:
      return `${link.rtt_ms}ms`;
  }
}

export function os_icon(machine, connections, local_os) {
  const os =
    machine == null
      ? local_os
      : connections.remotes.find((connection) => connection.machine === machine)?.os;
  return icon_for_os(os);
}

export function icon_for_os(os) {
  switch ((os ?? "").trim().toLowerCase()) {
    case "macos":
    case "darwin":
      return "icons/apple.svg";
    case "linux":
      return "icons/linux.svg";
    case "windows":
    case "win32":
      return "icons/windows.svg";
    default:
      return "icons/laptop.svg";
  }
}
