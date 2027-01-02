"use strict";

const $ = (id) => document.getElementById(id);
const state = { data: null, view: "board", query: "", segment: "", status: "", eventType: "", showDone: false,
  openTask: null, detailSignature: "", fetchedAt: 0, clockOffset: 0, fetching: false, lastFocus: null, lastFocusKey: null };
const labels = { ready: "Queued", claimed: "In progress", in_review: "In review", done: "Done", blocked: "Blocked" };
const viewLabels = { flow: ["Agent flow", "Assignments"], board: ["Task board", "All tasks"],
  agents: ["Agents & locks", "Assignments"], activity: ["Activity", "Recent activity"] };

function node(tag, className, text) {
  const item = document.createElement(tag);
  if (className) item.className = className;
  if (text !== undefined && text !== null) item.textContent = String(text);
  return item;
}
function button(text, className, action) {
  const item = node("button", className, text);
  item.type = "button";
  item.addEventListener("click", action);
  return item;
}
function clock() { return Date.now() / 1000 + state.clockOffset; }
function expiry(value) { return value === null || value === undefined ? null : Number(value); }
function ttl(value) {
  const end = expiry(value);
  if (!Number.isFinite(end)) return "No lease";
  const left = Math.ceil(end - clock());
  if (left <= 0) return "Expired";
  const hours = Math.floor(left / 3600), minutes = Math.floor((left % 3600) / 60), seconds = left % 60;
  if (hours) return hours + "h " + minutes + "m";
  return minutes + "m " + String(seconds).padStart(2, "0") + "s";
}
function lease(value) {
  const span = node("span", "lease");
  if (value !== null && value !== undefined) span.dataset.expiry = String(value);
  updateLease(span);
  return span;
}
function updateLease(span) {
  const end = span.dataset.expiry;
  span.textContent = end ? ttl(Number(end)) : "No lease";
  span.classList.toggle("expired", !!end && Number(end) <= clock());
  span.classList.toggle("urgent", !!end && Number(end) > clock() && Number(end) - clock() < 300);
}
function date(value) {
  if (value === null || value === undefined) return "Time unavailable";
  const stamp = new Date(Number(value) * 1000);
  return Number.isNaN(stamp.getTime()) ? "Time unavailable" : stamp.toLocaleString(undefined, { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
}
function relative(value) {
  const age = Math.max(0, clock() - Number(value));
  if (age < 60) return "Just now";
  if (age < 3600) return Math.floor(age / 60) + "m ago";
  if (age < 86400) return Math.floor(age / 3600) + "h ago";
  return Math.floor(age / 86400) + "d ago";
}
function openIntegrations() {
  return (state.data?.integrations || []).filter((row) => ["claimed", "checking", "verified"].includes(row.phase));
}
function integrationsFor(task) { return openIntegrations().filter((row) => row.task_id === task.id); }
function integrationWarning(row) {
  if (!["claimed", "checking", "verified"].includes(row.phase)) return "";
  if (row.stale_base === true) return "Base changed · re-verify";
  if (row.live === false || Number(row.expires_at) <= clock()) return "Integration lease expired";
  return "";
}
function attention(task) {
  return !!question(task) || !!task.expired || task.state === "blocked" || (task.blockers || []).length > 0 ||
    integrationsFor(task).some((row) => integrationWarning(row));
}
function avatar(agent) {
  return node("span", "avatar", (agent || "?").split(/[-_/ ]/).filter(Boolean).slice(0, 2).map((s) => s[0]).join("").toUpperCase());
}
function taskLink(id, title) {
  const link = button(title || id, "task-link", () => openTask(id));
  link.dataset.focus = "task:" + id;
  return link;
}
function displayTitle(title) {
  const text = String(title || ""), prefix = text.match(/^LID\s+([^:]+):\s*/);
  const stages = ["HLD", "LLD", "EARS", "Tests", "Code"];
  return prefix && prefix[1].split("+").every((part) => stages.includes(part.trim()))
    ? text.slice(prefix[0].length) : text;
}
function recovery(task) { return (task.blockers || []).find((b) => b.kind === "recovery"); }
function changeText(changes) {
  return ["staged", "unstaged", "untracked", "unmerged"].filter((k) => changes?.[k]).map((k) => changes[k] + " " + k).join(", ");
}
function recoveryText(block) {
  if (!block.resumable) return "Checkout needs attention · " + block.code.replaceAll("_", " ");
  return "Unfinished work · " + (changeText(block.changes) || block.code.replaceAll("_", " "));
}
function blockLabel(block) {
  if (block.kind === "recovery") return recoveryText(block);
  if (block.kind === "config") return "Configuration needs repair";
  if (block.kind === "dependency") return "Waiting on " + block.task_id;
  if (block.kind === "scope") return "Scope held by " + block.task_id;
  if (block.kind === "hotspot") return "Hotspot held by " + block.task_id;
  return block.detail || block.kind;
}
function blockerText(task) {
  if (task.claimable) return task.expired ? "Expired lease · reclaimable" : "";
  const blocks = task.blockers || [];
  // @spec WCTL-HAND-005
  if (task.state === "blocked") return ["Blocked", task.summary, ...blocks.map(blockLabel)].filter(Boolean).join(" · ");
  if (blocks.length) return (task.expired && !recovery(task) ? "Expired lease · " : "") + blocks.map(blockLabel).join(" · ");
  return "";
}
function matching(task) {
  const query = state.query.toLowerCase();
  const strings = [task.id, task.title, task.agent, task.segment, ...integrationsFor(task).map((i) => i.agent)];
  return (!query || strings.some((s) => String(s || "").toLowerCase().includes(query))) &&
    (!state.segment || task.segment === state.segment) &&
    (!state.status || (state.status === "attention" ? attention(task) : state.status === "claimable" ? task.claimable : state.status === "recovery" ? !!recovery(task) : task.state === state.status));
}
function taskCard(task) {
  const card = button("", "task-card", () => openTask(task.id));
  card.dataset.focus = "card:" + task.id;
  card.setAttribute("aria-label", task.id + " · " + task.title);
  const head = node("div", "card-head");
  head.append(node("span", "task-id", task.id), node("span", "segment-chip", task.segment));
  card.append(head, node("div", "task-title", displayTitle(task.title)));
  const blocks = blockerText(task);
  if (recovery(task)) { card.classList.add("needs-recovery"); head.append(node("span", "recovery-tag", "Needs recovery")); }
  if (blocks) card.append(node("div", "blocker-line", blocks));
  else if (task.claimable) card.append(node("div", "card-note", "Claimable · dependencies clear"));
  const integration = integrationsFor(task)[0];
  if (integrationWarning(integration || {}) && integration) card.append(node("div", "blocker-line", integrationWarning(integration)));
  const footer = node("div", "card-footer"), owner = node("span", "owner");
  const agent = task.state === "in_review" && integration ? integration.agent : task.agent;
  owner.append(avatar(agent), node("span", "owner-name", agent || (task.state === "done" ? "Completed" : "Unassigned")));
  owner.title = agent || "Unassigned";
  footer.append(owner);
  if (task.state === "claimed") footer.append(lease(task.lease_expires_at));
  else if (task.state === "in_review" && integration) footer.append(lease(integration.expires_at));
  else if (task.state === "in_review") footer.append(node("span", "", "Awaiting integrator"));
  else if (task.state === "done") footer.append(node("span", "", "Done"));
  card.append(footer);
  if (task.state === "claimed") card.append(node("span", "card-note", "Fence " + task.fence_token));
  return card;
}
function empty(title, description, className) {
  const section = node("div", className || "empty-state");
  section.append(node("h3", "", title), node("p", "", description));
  return section;
}
function renderBoard(tasks) {
  const board = node("div", "board");
  const latest = new Map();
  for (const event of state.data.events || []) latest.set(event.task_id, Math.max(latest.get(event.task_id) || 0, Number(event.id)));
  for (const [key, title, states] of [
    ["ready", "Queued", ["ready", "blocked"]], ["claimed", "In progress", ["claimed"]],
    ["in_review", "In review", ["in_review"]], ["done", "Done", ["done"]]
  ]) {
    const column = node("section", "board-column"), heading = node("h3", "column-heading");
    const all = tasks.filter((t) => states.includes(t.state));
    if (key === "done") all.sort((a, b) => Number(b.updated_at || 0) - Number(a.updated_at || 0) ||
      (latest.get(b.id) || 0) - (latest.get(a.id) || 0) || b.id.localeCompare(a.id, undefined, { numeric: true }));
    heading.append(node("span", "status-dot " + key), node("span", "", title), node("span", "column-count", all.length));
    column.append(heading);
    const list = node("div", "task-list");
    const shown = key === "done" && !state.showDone ? all.slice(0, 6) : all;
    for (const task of shown) list.append(taskCard(task));
    if (!all.length) list.append(node("div", "column-empty", state.query || state.segment || state.status ? "No matching tasks" : "No tasks here"));
    column.append(list);
    if (key === "done" && all.length > 6) {
      column.append(button(state.showDone ? "Show recent 6" : "Show all " + all.length + " completed tasks", "show-more", () => { state.showDone = !state.showDone; render(); }));
    }
    board.append(column);
  }
  return board;
}
function assignments(tasks) {
  const groups = new Map();
  const add = (agent, assignment) => { const name = agent || "Unassigned"; if (!groups.has(name)) groups.set(name, []); groups.get(name).push(assignment); };
  for (const task of tasks) {
    if (task.state === "claimed") add(task.agent, { task, integration: null });
    for (const integration of integrationsFor(task)) add(integration.agent, { task, integration });
  }
  const body = node("div");
  const lock = node("div", "lock-banner"), status = state.data.build_lock?.state || "unknown";
  const label = node("span");
  label.append(node("span", "label", "Shared build lock"), node("strong", "", status === "held" ? "Held" : status === "free" ? "Available" : "Unavailable"));
  lock.append(label, node("span", "inline-empty", status === "held" ? "Cargo builds are serialized" : status === "free" ? "Ready for the next build" : "Lock state could not be read"));
  body.append(lock);
  if (!groups.size) { body.append(empty("No active assignments", "Task and integration owners appear here when a lease is assigned.")); return body; }
  const grid = node("div", "agent-grid");
  for (const [agent, rows] of [...groups].sort(([a], [b]) => a.localeCompare(b))) {
    const card = node("article", "agent-card"), heading = node("div", "agent-heading"), title = node("div");
    title.append(node("h3", "", agent), node("p", "", rows.length + (rows.length === 1 ? " assignment" : " assignments")));
    heading.append(avatar(agent), title); card.append(heading);
    for (const { task, integration } of rows) {
      const item = node("div", "assignment"), top = node("div", "assignment-top");
      top.append(taskLink(task.id), lease(integration ? integration.expires_at : task.lease_expires_at));
      item.append(top, node("div", "assignment-title", displayTitle(task.title)));
      item.append(node("div", "card-note", integration ? "Integration · " + integration.phase + " · fence " + integration.fence : "Implementation · fence " + task.fence_token));
      if (integration && integrationWarning(integration)) item.append(node("div", "blocker-line", integrationWarning(integration)));
      item.append(node("div", "assignment-scope", (task.scope_paths || []).join(" · ")));
      card.append(item);
    }
    grid.append(card);
  }
  body.append(grid); return body;
}
function eventTitle(event) { return String(event.event_type || "event").replaceAll("_", " "); }
function eventRow(event, detailed) {
  const row = node("article", "activity-row"), icon = node("span", "event-icon", event.event_type?.includes("published") || event.event_type === "task_done" ? "✓" : "·");
  icon.setAttribute("aria-hidden", "true");
  const copy = node("div"), description = node("div", "event-description");
  description.append(taskLink(event.task_id), document.createTextNode(" · "), node("strong", "", eventTitle(event)));
  const sub = node("div", "event-sub", (event.agent || "System") + " · fence " + (event.fence_token ?? 0) + " · event " + event.id);
  copy.append(description, sub);
  if (detailed && event.payload !== undefined && event.payload !== null) {
    const disclosure = node("details"), summary = node("summary", "event-toggle", "Event data");
    disclosure.dataset.event = String(event.id); summary.dataset.focus = "event:" + event.id;
    const payload = typeof event.payload === "string" ? event.payload : JSON.stringify(event.payload, null, 2);
    disclosure.append(summary, node("pre", "event-payload", payload)); copy.append(disclosure);
  }
  const time = node("time", "event-time", relative(event.created_at));
  time.dateTime = new Date(Number(event.created_at) * 1000).toISOString(); time.title = date(event.created_at);
  if (detailed) { time.textContent = date(event.created_at); copy.append(time); row.append(icon, copy); }
  else row.append(icon, copy, time);
  return row;
}
function activity(tasks) {
  const matchingIds = new Set(tasks.map((t) => t.id));
  const events = (state.data.events || []).filter((event) => matchingIds.has(event.task_id) && (!state.eventType || event.event_type === state.eventType))
    .sort((a, b) => Number(b.id) - Number(a.id));
  $("result-count").textContent = events.length;
  if (!events.length) return empty("No matching activity", "Change your filters to see other task events.");
  const list = node("div", "activity-list");
  for (const event of events) list.append(eventRow(event, true));
  return list;
}
function options(select, values, current, first) {
  const signature = values.join("|");
  if (select.dataset.options === signature) return;
  select.dataset.options = signature;
  select.replaceChildren(node("option", "", first));
  select.firstChild.value = "";
  for (const value of values) { const option = node("option", "", value); option.value = value; select.append(option); }
  select.value = current;
}
function renderMetrics() {
  const tasks = state.data.tasks || [], integrations = openIntegrations();
  const taskLeases = tasks.filter((t) => t.state === "claimed" && Number(t.lease_expires_at) > clock());
  const reviewLeases = integrations.filter((i) => Number(i.expires_at) > clock());
  const agents = new Set([...taskLeases.map((t) => t.agent), ...reviewLeases.map((i) => i.agent)].filter(Boolean));
  $("count-ready").textContent = tasks.filter((t) => t.claimable).length;
  $("count-active").textContent = taskLeases.length + reviewLeases.length;
  $("count-review").textContent = tasks.filter((t) => t.state === "in_review").length;
  const needs = tasks.filter(attention), expired = tasks.filter((t) => t.expired).length, recover = tasks.filter(recovery).length;
  $("count-attention").textContent = needs.length;
  $("count-attention").classList.toggle("has-attention", needs.length > 0);
  $("hint-ready").textContent = "Dependencies and scopes clear";
  $("hint-active").textContent = agents.size + (agents.size === 1 ? " agent" : " agents") + " · implementation & integration";
  $("hint-attention").textContent = recover ? recover + (recover === 1 ? " task needs" : " tasks need") + " recovery · inspect before claiming" : expired ? expired + (expired === 1 ? " expired task lease" : " expired task leases") + " · inspect blockers" : needs.length ? "Dependencies, scope or review leases" : "No blockers or expired assignments";
}
function render() {
  const flow = state.view === "flow";
  $("flow-view").hidden = !flow || !state.data;
  $("flow-tools").hidden = $("flow-stats").hidden = !flow || !state.data;
  $("metrics").hidden = flow || !state.data;
  document.querySelector(".work-panel").hidden = flow && !!state.data;
  document.querySelector(".panel-toolbar").hidden = !state.data;
  if (!state.data) return;
  renderMetrics();
  const focused = document.activeElement?.dataset.focus;
  const taskList = state.data.tasks || [], tasks = taskList.filter(matching);
  const heading = viewLabels[state.view];
  document.title = heading[0] + (demo ? " · Demo" : "") + " · workctl";
  $("page-title").textContent = heading[0]; $("section-title").textContent = heading[1];
  $("result-count").textContent = tasks.length;
  document.querySelectorAll("[data-view]").forEach((link) => { const active = link.dataset.view === state.view; link.classList.toggle("active", active); if (active) link.setAttribute("aria-current", "page"); else link.removeAttribute("aria-current"); });
  if (flow) {
    renderFlow(taskList);
    if (focused && !document.querySelector("dialog[open]")) [...$("flow-view").querySelectorAll("[data-focus]")].find(el=>el.dataset.focus===focused)?.focus({preventScroll:true});
    return;
  }
  $("status-filter").hidden = state.view === "activity"; $("event-filter").hidden = state.view !== "activity";
  options($("segment"), [...new Set(taskList.map((t) => t.segment))].sort(), state.segment, "All segments");
  options($("event-type"), [...new Set((state.data.events || []).map((e) => e.event_type))].sort(), state.eventType, "All event types");
  $("clear-filters").hidden = !(state.query || state.segment || state.status || state.eventType);
  const content = $("content"); content.className = ""; content.setAttribute("aria-live", "off");
  content.replaceChildren(state.view === "board" ? renderBoard(tasks) : state.view === "agents" ? assignments(tasks) : activity(tasks));
  if (focused && !document.querySelector("dialog[open]")) [...content.querySelectorAll("[data-focus]")].find((item) => item.dataset.focus === focused)?.focus({ preventScroll: true });
}
function field(list, title, value, mono) {
  list.append(node("dt", "", title));
  const item = node("dd", mono ? "mono" : "", value === null || value === undefined || value === "" ? "—" : value); list.append(item);
  return item;
}
function section(parent, title) { const box = node("section", "detail-section"); box.append(node("h3", "", title)); parent.append(box); return box; }
function renderDetail(detail) {
  const task = detail.task, body = $("detail-content"), scroll = body.scrollTop;
  const active = document.activeElement, focused = active?.dataset.focus;
  const disclosures = new Set([...body.querySelectorAll("details[open]")].map((item) => item.dataset.event));
  body.replaceChildren();
  const badges = node("div", "detail-badges"), badge = node("span", "state-tag");
  badge.append(node("span", "status-dot " + task.state), document.createTextNode(labels[task.state] || task.state));
  badges.append(badge, node("span", "segment-chip", task.segment));
  body.append(badges);
  const title = node("h2", "detail-title", task.title); title.id = "detail-title"; body.append(title);
  $("detail-kicker").textContent = task.id + " / TASK DETAILS";
  if (question(task)) {
    const prompt = section(body,"Needs input");
    prompt.append(node("p","detail-summary",question(task)),button(demo?"Reply":"Draft reply","primary",()=>replyTo(task)));
  }
  const list = node("dl", "detail-grid");
  field(list, "Author", task.agent || "Unassigned");
  field(list, "Task fence", task.fence_token);
  if (task.state === "claimed") { const item = field(list, "Task lease", ""); item.replaceChildren(lease(task.lease_expires_at)); field(list, "Expires", date(task.lease_expires_at)); }
  field(list, "Claimability", task.claimable ? "Claimable" : recovery(task) ? "Needs recovery first" : task.state === "ready" || task.state === "blocked" || task.expired ? "Waiting on blockers" : "Not in queue");
  field(list, "Branch", task.branch, true);
  field(list, "Worktree", task.worktree_path, true);
  body.append(list);
  const block = recovery(task), others = (task.blockers || []).filter((b) => b.kind !== "recovery");
  if (block) {
    const box = section(body, "Recovery");
    box.append(node("div", "blocker-box", block.detail.replaceAll("`", "")));
    box.append(node("p", "card-note", block.resumable
      ? "Last held by " + (task.agent || "an earlier agent") + " at fence " + task.fence_token + ". Nobody can claim this task until someone reviews the work and resumes it in place."
      : "workctl will not write to this checkout. Fix it by hand, then inspect it again."));
    box.append(node("p", "card-note", "Inspect it from the repository. This changes nothing."), node("code", "command-line", "workctl recover " + task.id));
  }
  for (const other of others) body.append(node("div", "blocker-box", blockLabel(other) + " · " + other.detail));
  const blocked = blockerText(task);
  if (blocked && !(task.blockers || []).length) body.append(node("div", "blocker-box", blocked));
  const scope = section(body, "Scope"), scopeItems = node("div", "detail-scope");
  for (const path of task.scope_paths || []) scopeItems.append(node("span", "code-tag", path));
  scope.append(scopeItems); if (task.allow_hotspot) scope.append(node("p", "card-note", "Hotspot access assigned"));
  const dependencies = section(body, "Dependencies"), deps = task.depends_on || [];
  if (deps.length) { const links = node("div", "detail-deps"); for (const id of deps) { const dep = button(id, "", () => openTask(id)); dep.dataset.focus = "dependency:" + id; links.append(dep); } dependencies.append(links); }
  else dependencies.append(node("p", "inline-empty", "No dependencies"));
  const review = section(body, "Integration"), integration = detail.integration;
  if (integration) {
    const info = node("dl", "detail-grid");
    field(info, "Integrator", integration.agent || "Unassigned");
    field(info, "Phase", integration.phase);
    field(info, "Fence", integration.fence);
    if (["claimed", "checking", "verified"].includes(integration.phase)) { const item = field(info, "Lease", ""); item.replaceChildren(lease(integration.expires_at)); }
    field(info, "Source", integration.source_oid, true); field(info, "Base", integration.base_oid, true); field(info, "Candidate", integration.candidate_oid, true);
    review.append(info);
    const warning = integrationWarning(integration); if (warning) review.append(node("div", "blocker-box", warning));
  } else review.append(node("p", "inline-empty", "No integration assignment"));
  const submission = section(body, task.state === "blocked" ? "Reason for waiting" : "Submitted summary"); submission.append(node("p", "detail-summary", task.summary || "No submission recorded."));
  const history = section(body, "Task history"), events = [...(detail.events || [])].sort((a, b) => Number(a.id) - Number(b.id));
  if (events.length) { const eventsList = node("div", "detail-history"); for (const event of events) eventsList.append(eventRow(event, true)); history.append(eventsList); }
  else history.append(node("p", "inline-empty", "No events recorded."));
  body.querySelectorAll("details").forEach((item) => { item.open = disclosures.has(item.dataset.event); });
  body.scrollTop = scroll;
  if (focused) [...body.querySelectorAll("[data-focus]")].find((item) => item.dataset.focus === focused)?.focus({ preventScroll: true });
}
async function jsonRequest(url) {
  if (demo) return scenario.request(url);
  const controller = new AbortController(), timeout = setTimeout(() => controller.abort(), 8000);
  try {
    const response = await fetch(url, { signal: controller.signal, cache: "no-store", headers: { Accept: "application/json" } });
    const data = await response.json();
    if (!response.ok) throw new Error(data.error || "Request failed (" + response.status + ")");
    return data;
  } finally { clearTimeout(timeout); }
}
function detailSignature(detail) {
  const copy = { ...detail, task: { ...detail.task }, integration: detail.integration ? { ...detail.integration } : null };
  delete copy.task.lease_remaining_seconds;
  if (copy.integration) delete copy.integration.lease_remaining_seconds;
  return JSON.stringify(copy);
}
async function refreshDetail(force) {
  const id = state.openTask;
  if (!id) return;
  try {
    const detail = await jsonRequest("/api/tasks/" + encodeURIComponent(id));
    if (state.openTask !== id) return;
    const signature = detailSignature(detail);
    if (force || signature !== state.detailSignature) { renderDetail(detail); state.detailSignature = signature; }
  } catch (error) {
    if (state.openTask !== id) return;
    if (!state.detailSignature) { const errorView = empty("Task details unavailable", error.message); errorView.querySelector("h3").id = "detail-title"; $("detail-content").replaceChildren(errorView); }
    else showNotice("Task details could not refresh. Showing the last received task record. " + error.message, true);
  }
}
function openTask(id) {
  const dialog = $("task-dialog"), changed = state.openTask !== id;
  if (!dialog.open) { state.lastFocus = document.activeElement; state.lastFocusKey = document.activeElement?.dataset.focus; dialog.showModal(); $("close-detail").focus(); }
  if (changed) { state.openTask = id; state.detailSignature = ""; $("detail-content").scrollTop = 0; const loading = empty("Loading task…", id); loading.querySelector("h3").id = "detail-title"; $("detail-content").replaceChildren(loading); }
  refreshDetail(true);
}
function showNotice(text, error) { $("notice").textContent = text; $("notice").classList.toggle("error", !!error); $("notice").hidden = !text; }
function connection(live) {
  document.body.classList.toggle("stale",!live);
  $("connection-text").textContent = live ? (demo ? "Demo" : "Live") : state.data ? "Stale" : "Offline";
  document.querySelectorAll(".connection-dot").forEach((dot) => { dot.classList.toggle("live", live); dot.classList.toggle("stale", !live && !!state.data); });
}
async function refresh() {
  if (state.fetching) return;
  state.fetching = true; $("refresh").disabled = true; $("refresh").setAttribute("aria-busy", "true");
  try {
    const data = await jsonRequest("/api/state");
    state.data = data; state.clockOffset = Number(data.now_epoch) - Date.now() / 1000; state.fetchedAt = Date.now();
    const repository = data.repository || {};
    $("repo-name").textContent = repository.name || "Repository";

    $("repository-path").textContent = repository.path || "";
    $("main-ref").textContent = repository.target_branch || "";
    $("updated").textContent = "Updated just now";
    $("main-ref").title = repository.main_oid || "";
    connection(true); showNotice(""); render(); await refreshDetail(false);
  } catch (error) {
    connection(false);
    showNotice((state.data ? "Refresh interrupted. Showing the last received snapshot. " : "Workspace unavailable. ") + error.message, true);
    if (!state.data) { $("content").className = ""; $("content").replaceChildren(empty("Could not read the workspace", "Use Refresh to retry. Task data will appear when the local repository is available.")); }
  } finally { state.fetching = false; $("refresh").disabled = false; $("refresh").removeAttribute("aria-busy"); }
}
function switchView() {
  const view = location.hash.slice(1);
  state.view = Object.hasOwn(viewLabels,view) ? view : "flow";
  if(state.view!=="flow") expandMap(false);
  window.scrollTo({ top: 0 });
  render();
}
function clearFilters() {
  state.query = ""; state.segment = ""; state.status = ""; state.eventType = "";
  $("search").value = ""; $("segment").value = ""; $("status").value = ""; $("event-type").value = ""; render();
}
$("refresh").addEventListener("click", () => demo ? location.reload() : refresh());
$("search").addEventListener("input", (event) => { state.query = event.target.value; render(); });
$("segment").addEventListener("change", (event) => { state.segment = event.target.value; render(); });
$("status").addEventListener("change", (event) => { state.status = event.target.value; render(); });
$("event-type").addEventListener("change", (event) => { state.eventType = event.target.value; render(); });
$("clear-filters").addEventListener("click", clearFilters);
$("close-detail").addEventListener("click", () => $("task-dialog").close());
$("task-dialog").addEventListener("click", (event) => { if (event.target === $("task-dialog") && event.clientX < $("task-dialog").getBoundingClientRect().left) $("task-dialog").close(); });
$("task-dialog").addEventListener("close", () => {
  state.openTask = null; state.detailSignature = "";
  const replacement = [...document.querySelectorAll("[data-focus]")].find((item) => item.dataset.focus === state.lastFocusKey);
  (state.lastFocus?.isConnected ? state.lastFocus : replacement || $("main")).focus({ preventScroll: true });
});
document.querySelectorAll("[data-metric]").forEach((item) => item.addEventListener("click", () => {
  clearFilters();
  const metric = item.dataset.metric;
  if (metric === "active") { location.hash = "agents"; state.view = "agents"; }
  else { location.hash = "board"; state.view = "board"; state.status = metric === "ready" ? "claimable" : metric === "review" ? "in_review" : "attention"; $("status").value = state.status; }
  render();
}));
window.addEventListener("hashchange", switchView);
document.querySelectorAll("[data-view]").forEach((link) => link.addEventListener("click", () => window.scrollTo({ top: 0 })));
document.addEventListener("visibilitychange", () => { if (!document.hidden) refresh(); });
setInterval(() => { if (!document.hidden) refresh(); }, 5000);
setInterval(() => {
  if (document.hidden) return;
  document.querySelectorAll("[data-time]").forEach(el => el.textContent=relative(el.dataset.time));
  document.querySelectorAll("[data-expiry]").forEach(updateLease);
  if (state.fetchedAt) {
    const age = Math.floor((Date.now() - state.fetchedAt) / 1000);
    $("updated").textContent = age < 5 ? "Updated just now" : "Updated " + age + "s ago";
    if (age > 15) { connection(false); if ($("notice").hidden) showNotice("Snapshot is stale. Waiting for a successful refresh."); }
  }
}, 1000);
initFlow();
switchView();
refresh();
