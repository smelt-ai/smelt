export function act_of(status) {
  switch (status) {
    case "running":
      return "work";
    case "needs_you":
      return "call";
    default:
      return "rest";
  }
}

export function act_on_change(from, to) {
  if (to === "needs_you") return "call";
  if (to === "running") return "work";
  return from === "running" ? "cheer" : "rest";
}

export function conversation_key(machine, id) {
  return JSON.stringify([machine ?? null, id]);
}

export function empty_stage(oneShot) {
  return {
    oneShot,
    actors: new Map(),
    selected: null,
  };
}

function idle(stage, actor, now) {
  const length = stage.oneShot[actor.act];
  return length != null ? now - actor.since >= length : actor.act === "rest";
}

export function track(stage, rows, selected, now) {
  for (const [key, status] of rows) {
    const actor = stage.actors.get(key);
    let act;
    if (!actor) act = act_of(status);
    else if (actor.status !== status) act = act_on_change(actor.status, status);
    else continue;
    stage.actors.set(key, { status, act, since: now });
  }
  if (stage.actors.size !== rows.size) {
    for (const key of stage.actors.keys()) if (!rows.has(key)) stage.actors.delete(key);
  }
  if (stage.selected !== selected) {
    stage.selected = selected;
    if (selected != null) greet(stage, selected, now);
  }
}

export function greet(stage, key, now) {
  const actor = stage.actors.get(key);
  if (actor && idle(stage, actor, now)) stage.actors.set(key, { ...actor, act: "greet", since: now });
}
