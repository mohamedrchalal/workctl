"use strict";

// In-memory scenario. Never reads or writes the repository.
const demo = location.protocol === "file:" || new URLSearchParams(location.search).has("demo");
function createDemo() {
  const now = () => Math.floor(Date.now() / 1000);
  const tasks = [],
    events = [];
  const jobs = [
    ["Atlas", "API", "Wire up session refresh"],
    ["Nova", "UI", "Build the command palette"],
    ["Scout", "QA", "Test checkout retries"],
    ["Pixel", "UI", "Design the empty state"],
    ["Echo", "Data", "Index activity events"],
    ["Bolt", "Infra", "Cache build artifacts"],
    [null, "API", "Add webhook retries"],
    [null, "UI", "Polish search results"],
    [null, "QA", "Test invite links"],
    [null, "Infra", "Split vendor bundles"],
    [null, "Data", "Backfill workspace IDs"],
    [null, "UI", "Add keyboard shortcuts"],
    [null, "API", "Validate file uploads"],
    [null, "QA", "Test offline sync"],
  ];
  function record(t, event_type, age = 0, payload = {}) {
    t.updated_at = now() - age;
    events.unshift({
      id: events.length + 1,
      task_id: t.id,
      event_type,
      agent: t.agent,
      created_at: t.updated_at,
      fence_token: t.fence_token,
      payload,
    });
  }
  function claim(t, agent, age = 0) {
    Object.assign(t, {
      agent,
      state: "claimed",
      claimable: false,
      fence_token: 1,
      branch: "task/" + t.id.toLowerCase(),
      lease_expires_at: now() - age + 1800,
    });
    record(t, "task_claimed", age);
  }
  function deliver(t, age = 0) {
    t.state = "in_review";
    t.summary = t.agent + " submitted " + t.title.toLowerCase() + " for review.";
    record(t, "task_finished", age, { summary: t.summary });
  }
  function ask(t, question, choices, age) {
    Object.assign(t, { question, choices });
    record(t, "input_requested", age, { question });
  }
  for (const [agent, segment, title] of jobs) {
    const t = {
      id: "T-" + (124 + tasks.length),
      title,
      segment,
      claimable: true,
      state: "ready",
      scope_paths: ["src/" + segment.toLowerCase() + "/" + (124 + tasks.length) + "/**"],
      blockers: [],
      depends_on: [],
    };
    tasks.push(t);
    record(t, "task_added", 740 - tasks.length * 10);
  }
  claim(tasks[3], "Pixel", 450);
  claim(tasks[1], "Nova", 330);
  claim(tasks[5], "Bolt", 280);
  ask(
    tasks[3],
    "Should the empty state show sample projects or start blank?",
    ["Show samples", "Start blank"],
    180
  );
  claim(tasks[4], "Echo", 114);
  ask(tasks[1], "Which shortcut should open the command palette?", ["Ctrl + K", "Ctrl + P"], 65);
  claim(tasks[2], "Scout", 38);
  deliver(tasks[5], 17);
  claim(tasks[0], "Atlas", 4);
  let turn = 0;
  function step() {
    const ready = tasks.find((t) => t.claimable);
    const nextPrompt = tasks[6];
    if (nextPrompt.state === "claimed" && !nextPrompt.asked) {
      nextPrompt.asked = true;
      ask(nextPrompt, "Should I retry failed webhooks three times or five?", ["Three times", "Five times"], 0);
      return true;
    }
    const review = tasks.filter((t) => t.state === "in_review").sort((a, b) => a.updated_at - b.updated_at);
    const busy = tasks
      .filter((t) => t.state === "claimed" && !t.question)
      .sort((a, b) => a.updated_at - b.updated_at);
    if (ready && review.length && (turn++ % 2 === 0 || !busy.length)) {
      review[0].state = "done";
      record(review[0], "task_done");
      claim(ready, review[0].agent);
    } else if (busy.length) deliver(busy[0]);
    else return false;
    return true;
  }
  function reply(t, answer) {
    delete t.question;
    record(t, "input_received", 0, { answer });
  }
  function request(url) {
    if (url === "/api/state")
      return {
        tasks,
        events,
        integrations: [],
        now_epoch: now(),
        build_lock: { state: "free" },
        repository: { name: "orbit-web", target_branch: "main", path: "Demo workspace · Sample data only" },
      };
    const task = tasks.find((t) => t.id === decodeURIComponent(url.split("/").pop()));
    return { task, events: events.filter((e) => e.task_id === task.id) };
  }
  return { request, step, reply };
}
const scenario = demo ? createDemo() : null;
