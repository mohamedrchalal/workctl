"use strict";

const paths = {
  flow: "M8 12H3m18 0h-5M12 8V3m0 18v-5M8 8h8v8H8zM2 10v4m20-4v4M10 2h4m-4 20h4",
  board: "M3 4h18v16H3zM9 4v16m6-16v16",
  agents:
    "M15 20v-2a5 5 0 00-5-5H7a5 5 0 00-5 5v2M12 7a3.5 3.5 0 11-7 0 3.5 3.5 0 017 0M16 4a3.5 3.5 0 010 6.8M17 13a5 5 0 015 5v2",
  pulse: "M2 12h5l3-9 4 18 3-9h5",
  repo: "M6 21V9m0 0a3 3 0 100-6 3 3 0 000 6zm0 8c8 0 12-2 12-8m0 0a3 3 0 100-6 3 3 0 000 6z",
  chat: "M3 4h18v13H9l-6 4zM8 9h8m-8 4h5",
  refresh: "M20 11a8 8 0 10-2 7M20 4v7h-7",
  arrow: "M4 12h16m-6-6 6 6-6 6",
  package: "M12 2 2.8 7v10L12 22l9.2-5V7zM3 7l9 5 9-5M12 12v10M7.5 4.5l9 5V14",
  pause: "M8 5v14m8-14v14",
  play: "M7 4v16l12-8z",
  expand: "M9 4H4v5m11-5h5v5M4 15v5h5m11-5v5h-5",
  shrink: "M4 9h5V4m11 5h-5V4m-6 16v-5H4m11 5v-5h5",
  reply: "M10 5 3 11l7 6v-4c5 0 8 1 11 6 0-7-3-10-11-10z",
  check: "M4 12l5 5 11-11",
  claim: "M5 19 19 5M7 5h12v12",
  queue: "M3 6h18M3 12h18M3 18h18",
  next: "M9 5l7 7-7 7",
};
function svg(tag, attrs, parent) {
  const el = document.createElementNS("http://www.w3.org/2000/svg", tag);
  for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
  parent?.append(el);
  return el;
}
function icon(name) {
  const art = svg("svg", {
    viewBox: "0 0 24 24",
    width: 18,
    height: 18,
    fill: "none",
    stroke: "currentColor",
    "stroke-width": 1.75,
    "stroke-linejoin": "round",
    "stroke-linecap": "round",
    "aria-hidden": true,
  });
  svg("path", { d: paths[name] }, art);
  return art;
}
function tool(el, name, label) {
  el.replaceChildren(icon(name));
  el.dataset.tip = label;
  el.setAttribute("aria-label", label);
}

// Pixel portraits are stable across snapshots, including each agent's accent and silhouette.
function portrait(name) {
  let seed = 0;
  for (const ch of name) seed = (seed * 31 + ch.codePointAt(0)) >>> 0;
  const n = ["Atlas", "Nova", "Scout", "Pixel", "Echo", "Bolt"].indexOf(name);
  const index = n < 0 ? seed % 6 : n;
  const robot = svg("svg", {
    viewBox: "0 0 24 24",
    class: "robot bot" + index,
    "aria-hidden": true,
    "shape-rendering": "crispEdges",
  });
  const rect = (x, y, width, height, fill = "currentColor", parent = robot) =>
    svg("rect", { x, y, width, height, fill }, parent);
  const ink = "#100f1b",
    light = "#ffffff",
    shade = "#18162d";
  const part = (x, y, w, h) => rect(x, y, w, h);
  if (index === 0 || index === 4) {
    part(11, 3, 2, 5);
    part(10, 1, 4, 3);
    rect(11, 1, 2, 1, light);
  } else if (index === 1 || index === 3) {
    part(4, 2, 2, 6);
    part(18, 2, 2, 6);
    part(6, 4, 2, 3);
    part(16, 4, 2, 3);
  } else if (index === 2) {
    part(7, 4, 10, 4);
    part(9, 2, 6, 2);
  } else {
    part(9, 3, 3, 5);
    part(12, 1, 4, 3);
  }
  part(5, 6, 14, 15);
  part(3, 8, 18, 11);
  part(1, 11, 2, 6);
  part(21, 11, 2, 6);
  if (index === 4 || index === 2) {
    part(0, 9, 2, 5);
    part(22, 9, 2, 5);
  }
  rect(5, 6, 14, 1, light).setAttribute("opacity", 0.62);
  rect(3, 17, 18, 2, shade).setAttribute("opacity", 0.25);
  rect(5, 19, 14, 2, shade).setAttribute("opacity", 0.38);
  rect(6, 9, 12, 8, ink);
  rect(5, 10, 14, 6, ink);
  const eyes = svg("g", { class: "eyes" }, robot);
  for (const x of [8, 14]) {
    if (index === 3) {
      rect(x - 1, 12, 4, 2, "currentColor", eyes);
      rect(x, 11, 2, 4, "currentColor", eyes);
    } else if (index === 5) {
      rect(x - 1, 12, 4, 2, "currentColor", eyes);
    } else {
      rect(x, 11, index === 2 ? 3 : 2, 4, "currentColor", eyes);
      rect(x, 11, 1, 1, light, eyes);
    }
  }
  rect(10, 18, 4, 1, ink);
  part(5, 21, 4, 2);
  part(15, 21, 4, 2);
  return robot;
}

function drawCore(root) {
  const defs = svg("defs", {}, root);
  function paint(id, colors) {
    const g = svg("linearGradient", { id, x2: "95%", y2: "75%" }, defs);
    colors.forEach((c, i) => svg("stop", { offset: i / (colors.length - 1), "stop-color": c }, g));
  }
  paint("lid", ["#215958", "#143137", "#14605a"]);
  paint("wall", ["#339580", "#123335", "#101a27", "#2d8171"]);
  paint("glass", ["#a3ffe1", "#44f8c6", "#18afa0"]);
  const line = (p, d, stroke, fill = "none", width = 1) =>
    svg("path", { d, fill, stroke, "stroke-width": width, "stroke-linejoin": "round" }, p);
  for (const [r, dash] of [
    [114, "2 6"],
    [103, "80 7 2 7"],
    [94, "1 5"],
  ])
    svg("circle", { r, stroke: "#4b968b", opacity: 0.45, "stroke-dasharray": dash, fill: "none" }, root);
  for (let i = 0; i < 4; i++) {
    const axis = svg("g", { transform: "rotate(" + i * 90 + ")" }, root);
    line(axis, "M-6-103H6M0-109v12", "#80b9ad");
  }
  for (let i = 2; i >= 0; i--) {
    const g = svg("g", { transform: "translate(0 " + (i * 18 - 8) + ")" }, root);
    line(g, "M-71 0v10L0 50l71-40V0", "#46b69e", "url(#wall)");
    line(g, "M0 40v10M-63 10l14 8m3 2 5 3m42 22 66-37", "#64ffe1", undefined, 1.4);
    for (let j = 0; j < 3; j++)
      line(g, "M" + (42 + j * 7) + " " + (21 - 4 * j) + "l3-2", "#bcffed", undefined, 2.6);
    line(g, "M-71 0 0-40 71 0 0 40Z", "#66ffda", "url(#lid)", 1.4);
    line(g, "M-58 0 0-32 58 0 0 32Z", "#5ecfb1");
  }
  const cube = svg("g", { class: "cube" }, root);
  line(cube, "M0-76 36-56 0-36-36-56Z", "#d0fff4", "url(#glass)", 1.3);
  line(cube, "M-36-56 0-36V5l-36-20Z", "#8bffdf", "#1aab91", 1.2);
  line(cube, "M36-56 0-36V5l36-20Z", "#8bffdf", "#126859", 1.2);
  for (let j = 1; j < 4; j++) {
    line(cube, "M-36 " + (-56 + j * 10) + "l36 20 36-20", "#84ffda77");
    line(cube, "M" + -j * 9 + " " + (-36 - 5 * j) + "v40M" + j * 9 + " " + (-36 - 5 * j) + "v40", "#84ffda77");
  }
  line(cube, "M-18-56 0-66 18-56 0-46Z", "#f6fffc", "none", 1.6);
  for (const [x, y, s] of [
    [-56, -37, 4],
    [-47, -54, 2],
    [47, -35, 4],
    [55, -50, 2],
    [27, -69, 2],
    [-28, -73, 3],
  ])
    svg("rect", { x, y, width: s, height: s, fill: "#6afede" }, cube);
}

let priorStations = new Map(),
  lastEvent = null;
let page = 0,
  paused = matchMedia("(prefers-reduced-motion: reduce)").matches;
let lastMap = "",
  lastInbox = "",
  replying = null;
const pageSize = 6;
function question(t) {
  if (demo && t.question) return t.question;
  return ["blocked", "in_review"].includes(t.state) ? t.summary?.match(/^\s*Question:\s*([\s\S]+)/i)?.[1] : null;
}
function requestText(t) {
  const integration = integrationsFor(t)[0];
  return (
    question(t) ||
    (recovery(t) && recoveryText(recovery(t))) ||
    (integration && integrationWarning(integration)) ||
    (t.expired || t.state === "blocked" || t.blockers?.some((b) => b.kind === "config") ? blockerText(t) : "")
  );
}
function rowsForMap(tasks) {
  const rows = [];
  for (const t of tasks) {
    const reviewing = integrationsFor(t)[0];
    if (t.agent && (t.state === "claimed" || t.state === "in_review" || t.state === "blocked")) {
      const kind = requestText(t) ? "asking" : t.state === "in_review" ? "delivered" : "working";
      const what = question(t)
        ? "Needs input"
        : recovery(t)
        ? "Recovery"
        : t.expired
        ? "Expired"
        : t.state === "blocked"
        ? "Blocked"
        : kind === "delivered"
        ? "Delivered"
        : t.state === "in_review"
        ? "In review"
        : "Working";
      rows.push({ t, agent: t.agent, kind, what });
    }
    if (reviewing) {
      rows.push({
        t,
        agent: reviewing.agent,
        kind: integrationWarning(reviewing) ? "asking" : "working",
        what: integrationWarning(reviewing) ? "Check review" : "Reviewing",
      });
    }
  }
  return rows;
}
function station({ t, agent, kind, what }, i, total) {
  const b = button("", "station " + kind, () => openTask(t.id));
  b.dataset.focus = "station:" + agent + ":" + t.id;
  const leftCount = Math.ceil(total / 2);
  const side = Number(i >= leftCount);
  const count = side ? total - leftCount : leftCount;
  const pos = side ? i - leftCount : i;
  b.classList.add(side ? "right" : "left");
  b.style.setProperty("--y", ((pos + 0.5) / count) * 100 + "%");
  const head = node("span", "identity");
  head.append(node("b", "", agent), node("small", "", t.id));
  const status = node("span", "status");
  if (kind === "working") {
    const wave = node("span", "wave");
    for (let j = 0; j < 5; j++) wave.append(node("i"));
    status.append(wave);
  } else status.append(icon(kind === "asking" ? "chat" : "check"));
  status.append(what);
  const info = node("span", "info");
  info.append(head, node("span", "subject", displayTitle(t.title)), status);
  b.append(portrait(agent), info);
  b.setAttribute("aria-label", [agent, what, t.id, t.title].join(" · "));
  return b;
}
function connect() {
  const canvas = $("routes"),
    stage = $("stage");
  if (!stage.offsetWidth) return;
  canvas.replaceChildren();
  const w = stage.clientWidth,
    h = stage.clientHeight;
  const phone = matchMedia("(max-width: 680px)").matches;
  [...$("stations").children].forEach((b, i) => {
    const right = b.classList.contains("right");
    const x = b.offsetLeft + (right ? 0 : b.offsetWidth);
    const y = b.offsetTop;
    const sign = right ? 1 : -1,
      cx = w / 2,
      cy = h / 2;
    let d;
    if (phone) {
      const xx = b.offsetLeft + b.offsetWidth / 2,
        yy = b.offsetTop;
      d = "M" + cx + " 114 V" + (yy - 13) + " H" + xx + " V" + yy;
    } else {
      const a = cx + sign * Math.min(72, w * 0.075),
        mid = (a + x) / 2;
      d = "M" + a + " " + cy + " C" + mid + " " + cy + " " + mid + " " + y + " " + x + " " + y;
    }
    const g = svg("g", { class: b.classList[1] }, canvas);
    const p = svg("path", { d, fill: "none", stroke: "currentColor", "stroke-width": 1.5, opacity: 0.65 }, g);
    if (b.classList.contains("asking")) p.setAttribute("stroke-dasharray", "5 5");
    const end = p.getPointAtLength(p.getTotalLength());
    svg("circle", { cx: end.x, cy: end.y, r: 4, fill: "currentColor" }, g);
    const packet = svg("g", { class: "packet" }, g);
    packet.style.offsetPath = 'path("' + d + '")';
    packet.style.animationDelay = -i * 0.71 - 0.45 + "s";
    if (b.dataset.transfer && !paused) {
      const reverse = !b.classList.contains("working");
      const cargo = svg("g", { class: "cargo" }, g);
      cargo.style.offsetPath = packet.style.offsetPath;
      svg("rect", { x: -12, y: -12, width: 24, height: 24, fill: "#111119", stroke: "currentColor" }, cargo);
      const symbol = icon(b.classList.contains("asking") ? "chat" : "package");
      symbol.setAttribute("x", -9);
      symbol.setAttribute("y", -9);
      cargo.append(symbol);
      cargo.style.animationDirection = reverse ? "reverse" : "normal";
      cargo.addEventListener("animationend", () => cargo.remove(), { once: true });
    }
    delete b.dataset.transfer;
    svg("circle", { r: 8, fill: "currentColor", opacity: 0.16 }, packet);
    svg("circle", { r: 3.6, fill: "currentColor" }, packet);
    svg("circle", { r: 1.4, fill: "white" }, packet);
  });
}
function drawMap(rows, queued) {
  const pages = Math.max(1, Math.ceil(rows.length / pageSize));
  page = Math.min(pages - 1, page);
  const slice = rows.slice(page * pageSize, (page + 1) * pageSize);
  $("queue-count").textContent = queued + " claimable";
  const signature = JSON.stringify([
    page,
    rows.length,
    slice.map(({ t, agent, kind, what }) => [t.id, t.title, agent, kind, what]),
  ]);
  if (lastMap === signature) return;
  lastMap = signature;
  const latest = state.data.events[0]?.id ?? 0;
  const updated = new Set(
    lastEvent === null ? [] : state.data.events.filter((e) => e.id > lastEvent).map((e) => e.task_id)
  );
  lastEvent = latest;
  const next = new Map();
  const cards = slice.map((row, i) => {
    const b = station(row, i, slice.length);
    const key = JSON.stringify([row.agent, row.t.id]);
    if ((updated.has(row.t.id) || priorStations.has(key)) && priorStations.get(key) !== row.kind)
      b.dataset.transfer = "true";
    next.set(key, row.kind);
    return b;
  });
  priorStations = next;
  $("stations").replaceChildren(...cards);
  $("paging").hidden = pages === 1 && !!rows.length;
  if (pages > 1) {
    const prev = button("‹", "tool", () => {
      page--;
      render();
    });
    const next = button("›", "tool", () => {
      page++;
      render();
    });
    prev.disabled = page === 0;
    next.disabled = page === pages - 1;
    prev.setAttribute("aria-label", "Previous assignments");
    next.setAttribute("aria-label", "Next assignments");
    $("paging").replaceChildren(
      prev,
      node("span", "", page + 1 + " / " + pages + " · " + rows.length + " assignments"),
      next
    );
  } else if (!rows.length) $("paging").textContent = "No active assignments or submissions";
  connect();
}
function renderInbox(requests) {
  const key = JSON.stringify(requests.map((t) => [t.id, t.agent, t.updated_at, requestText(t)]));
  if (key === lastInbox) return;
  lastInbox = key;
  $("ask-count").textContent = requests.length;
  const list = $("requests");
  list.replaceChildren();
  for (const t of requests) {
    const entry = node("article", "request");
    const agent = node("div", "asker");
    agent.append(portrait(t.agent || "workctl"), node("b", "", t.agent || "workctl"), node("small", "", t.id));
    const time = node("time", "", relative(t.updated_at));
    time.dataset.time = t.updated_at;
    agent.append(time);
    const actions = node("div", "actions");
    if (question(t)) {
      const reply = button("Reply", "primary", () => replyTo(t));
      reply.prepend(icon("reply"));
      reply.dataset.focus = "reply:" + t.id;
      actions.append(reply);
    }
    const detail = taskLink(t.id, "View task");
    detail.append(icon("next"));
    actions.append(detail);
    entry.append(agent, node("p", "", requestText(t)), actions);
    list.append(entry);
  }
  if (!requests.length) list.append(node("p", "quiet", "No open questions or interventions."));
}
function replyTo(t) {
  replying = { id: t.id, question: question(t), agent: t.agent, fence: t.fence_token };
  $("reply-agent").textContent = t.agent + " / " + t.id;
  $("reply-title").textContent = replying.question;
  $("choices").replaceChildren(
    ...(t.choices || []).map((c) =>
      button(c, "choice", () => {
        $("answer").value = c;
        $("answer").focus();
      })
    )
  );
  $("answer").value = "";
  $("reply-note").textContent = demo
    ? "Demo only. Your answer resumes this simulated task."
    : "Copy your reply and paste it into the agent’s chat. This dashboard is read only.";
  $("respond").textContent = demo ? "Send demo reply" : "Copy reply";
  $("reply").showModal();
  $("answer").focus();
}
async function submitReply(event) {
  event.preventDefault();
  const t = state.data.tasks.find((t) => t.id === replying.id);
  if (!demo && document.body.classList.contains("stale")) {
    $("reply-note").textContent = "Snapshot is stale. Wait for the next refresh to check this request.";
    return;
  }
  if (!t || question(t) !== replying.question || t.agent !== replying.agent || t.fence_token !== replying.fence) {
    $("reply-note").textContent = "This request changed. Reopen it to check the latest details.";
    return;
  }
  const answer = $("answer").value.trim();
  if (!answer) {
    $("answer").focus();
    return;
  }
  if (demo) {
    scenario.reply(t, answer);
    $("reply").close();
    refresh();
  } else {
    try {
      await navigator.clipboard.writeText(t.id + " · " + t.agent + " — " + answer);
      $("reply-note").textContent = "Copied. Paste into the agent’s chat to send.";
    } catch {
      $("answer").select();
      $("reply-note").textContent = "Clipboard unavailable. Copy the selected reply manually.";
    }
  }
}
const verbs = {
  task_claimed: ["claim", "Claimed"],
  task_finished: ["package", "Delivered"],
  task_done: ["check", "Completed"],
  task_added: ["queue", "Queued"],
  input_requested: ["chat", "Requested input"],
  input_received: ["reply", "You replied"],
  task_recovered: ["refresh", "Recovered"],
  integration_published: ["check", "Published"],
};
function feedItem(e, task) {
  const [glyph, verb] = verbs[e.event_type] || ["pulse", eventTitle(e)];
  const row = button("", "event " + glyph, () => openTask(e.task_id));
  row.dataset.focus = "event-link:" + e.id;
  const time = node("time", "", new Date(e.created_at * 1000).toTimeString().slice(0, 8));
  row.append(
    time,
    icon(glyph),
    node("b", "", e.agent || "System"),
    node("span", "verb", verb),
    node("small", "", e.task_id),
    node("span", "subject", displayTitle(task?.title))
  );
  return row;
}
function renderFlow(tasks) {
  const rows = rowsForMap(tasks);
  // Keep agents in place when they exchange a delivery for their next task.
  const order = new Map();
  for (const t of tasks) if (t.agent && !order.has(t.agent)) order.set(t.agent, order.size);
  rows.sort((a, b) => (order.get(a.agent) ?? Infinity) - (order.get(b.agent) ?? Infinity));
  const requests = tasks.filter(requestText).sort((a, b) => b.updated_at - a.updated_at);
  const deliveries = tasks
    .filter((t) => t.state === "in_review" || t.state === "done")
    .sort((a, b) => b.updated_at - a.updated_at);
  const total = new Set(rows.map((r) => r.agent)).size;
  $("flow-stats").replaceChildren(
    ...[
      [total, total === 1 ? "agent" : "agents", "agents"],
      [rows.filter((r) => r.kind === "working").length, "working", "working"],
      [requests.length, "need input", "asking"],
      [deliveries.length, "delivered", "delivered"],
    ].map(([n, label, kind]) => {
      const el = node("span", kind);
      el.append(node("b", "", n), " " + (n === 1 && kind === "asking" ? "needs input" : label));
      return el;
    })
  );
  drawMap(rows, tasks.filter((t) => t.claimable).length);
  renderInbox(requests);
  $("delivery-count").textContent = deliveries.length;
  $("received").replaceChildren(
    ...deliveries.map((t) => {
      const entry = button("", "receipt", () => openTask(t.id));
      entry.dataset.focus = "receipt:" + t.id;
      const copy = node("span");
      copy.append(
        node("b", "subject", displayTitle(t.title)),
        node(
          "small",
          "",
          t.id + " · " + (t.agent || "Unassigned") + " · " + (t.state === "done" ? "Done" : "In review")
        )
      );
      entry.append(icon("package"), copy, icon("next"));
      return entry;
    })
  );
  if (!deliveries.length) $("received").append(node("p", "quiet", "Submissions will appear here."));
  const ids = new Map(tasks.map((t) => [t.id, t]));
  const events = state.data.events.slice(0, 7);
  $("feed").replaceChildren(...events.map((e) => feedItem(e, ids.get(e.task_id))));
  if (!events.length) $("feed").append(node("p", "quiet", "No recent events."));
}

function setPaused(value) {
  paused = value;
  document.body.classList.toggle("paused", value);
  tool($("pause"), value ? "play" : "pause", value ? "Resume motion" : "Pause motion");
}
function expandMap(on) {
  document.body.classList.toggle("expanded", on);
  tool($("expand"), on ? "shrink" : "expand", on ? "Restore layout" : "Expand map");
}
function initFlow() {
  document.querySelectorAll("[data-icon]").forEach((el) => el.replaceWith(icon(el.dataset.icon)));
  drawCore($("core"));
  new ResizeObserver(connect).observe($("stage"));
  $("hub").onclick = () => document.querySelector('[data-metric="ready"]').click();
  $("dismiss").onclick = () => $("reply").close();
  $("response").onsubmit = submitReply;
  $("pause").onclick = () => setPaused(!paused);
  $("expand").onclick = () => expandMap(!document.body.classList.contains("expanded"));
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && !document.querySelector("dialog[open]")) expandMap(false);
  });
  setPaused(paused);
  matchMedia("(prefers-reduced-motion: reduce)").addEventListener("change", (e) => setPaused(e.matches));
  $("key").onclick = () => $("map-key").showModal();
  for (const [name, label] of Object.entries({
    flow: "Agent flow",
    board: "Task board",
    agents: "Agents and locks",
    pulse: "Activity",
    repo: "Repository",
    refresh: demo ? "Restart demo" : "Refresh snapshot",
    queue: "Claimable work in the central queue",
    claim: "Agent claimed a task",
    chat: "Question or intervention needed",
    reply: "Reply to a question",
    package: "Delivery submitted for review or completed",
    check: "Submission on the map or completion in the stream",
    next: "Open task",
    arrow: "Open activity",
    pause: "Pause motion",
    play: "Resume motion",
    expand: "Expand map",
    shrink: "Restore layout",
  })) {
    const p = node("p");
    p.append(icon(name), label);
    $("legend").append(p);
  }
  $("legend").append(
    node(
      "p",
      "",
      "Mint dots travel to working agents. Violet dots return with deliveries. Dashed amber links mark requests for attention. Motion shows status, not measured progress."
    )
  );
  if (!demo) return;
  $("mode").href = "/#flow";
  $("mode").textContent = "Exit demo";
  $("mode").hidden = location.protocol === "file:";
  $("polling-note").textContent = "Simulation · Local only";
  tool($("refresh"), "refresh", "Restart demo");
  let elapsed = 0;
  setInterval(() => {
    if (paused || document.hidden || state.view !== "flow" || document.querySelector("dialog[open]")) return;
    if (++elapsed >= 9) {
      elapsed = 0;
      if (scenario.step()) refresh();
    }
  }, 1000);
}
