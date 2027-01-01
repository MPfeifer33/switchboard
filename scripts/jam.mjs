// Run from the checkout being handed off. No git writes, builds or agent commands.
import { execFileSync } from "node:child_process";
import { createInterface } from "node:readline/promises";

const server = process.env.SWITCHBOARD_SERVER || "http://127.0.0.1:7373";
const scope = { room_id: "game-jam", thread_id: "playtest" };
const query = new URLSearchParams(scope);
const dev = "agent.codex.fedora", qa = "agent.codex.windows";

function cleanHead() {
  const git = (...args) => execFileSync("git", ["--no-optional-locks", ...args],
    { encoding: "utf8", timeout: 10000 }).trim();
  const head = git("rev-parse", "--verify", "HEAD^{commit}");
  if (git("status", "--porcelain", "--untracked-files=normal", "--ignore-submodules=none")) {
    throw Error("A clean Git checkout is required");
  }
  return head;
}

async function api(path, body) {
  if (!/^http:\/\/127\.0\.0\.1:\d+$/.test(server)) throw Error("Expected a loopback hub");
  const res = await fetch(server + path, {
    method: body ? "POST" : "GET", redirect: "error", signal: AbortSignal.timeout(8000),
    headers: { "Content-Type": "application/json" }, body: JSON.stringify(body),
  });
  if (!res.ok) throw Error(`HTTP ${res.status} on ${path}. Inspect the task list before retrying.`);
  return res.json();
}

async function run([command, id, arg, ...rest]) {
  if (!/^[a-z0-9][a-z0-9_-]{0,63}$/.test(id ?? "") || rest.length) {
    throw Error("Use a short lowercase task ID and quote the title");
  }
  const tasks = await api("/tasks?" + query);
  const find = name => tasks.find(task => task.id === name);
  const build = find(id), test = find(id + ".windows");
  if (command === "plan" && arg?.trim()) {
    // Two independent writes. A rerun can finish a matching, interrupted plan.
    if (test || (build && (build.title !== arg || build.owner !== dev ||
        build.status !== "assigned" || build.depends_on.length))) {
      throw Error("Task ID in use. Inspect the existing plan.");
    }
    const assign = (id, title, owner, depends_on) =>
      api("/tasks", { ...scope, id, title, from: dev, owner, depends_on });
    return [build || await assign(id, arg, dev, []),
      await assign(id + ".windows", "Verify on Windows: " + arg, qa, [id])];
  }
  if (build?.owner !== dev || test?.owner !== qa || test.depends_on.length !== 1 ||
      test.depends_on[0] !== id) throw Error("Expected a matching implementation and Windows task");
  if (command === "check" && !arg) {
    const commit = cleanHead();
    if (build.status !== "complete" || build.evidence !== "git:" + commit) {
      throw Error("Checkout does not match the completed revision");
    }
    return { task: test.id, owner: test.owner, commit, completion: build.event_id };
  }
  if (build.status !== "review") throw Error("Implementation must be in review");
  const commit = cleanHead();
  if (command === "request" && !arg) {
    return api("/events", { ...scope, type: "approval_request",
      sender: { id: dev, kind: "agent", display_name: "Fedora Codex" },
      body: { task: id, revision: build.event_id, commit,
        text: `Approve Windows handoff of ${id} at ${commit}? No build or push included.` } });
  }
  if (command !== "release" || !/^evt_\d{12,}$/.test(arg ?? "")) {
    throw Error("Expected plan ID TITLE, request ID, release ID REQUEST_EVENT, or check ID");
  }
  const after = BigInt(arg.slice(4)) - 1n;
  const [request] = await api(`/events?${query}&after_seq=${after}&limit=1`);
  if (request?.id !== arg || request.type !== "approval_request" || request.sender.id !== dev ||
      request.body?.task !== id || request.body.revision !== build.event_id || request.body.commit !== commit) {
    throw Error("Missing or stale handoff request");
  }
  if (!process.stdin.isTTY || !process.stderr.isTTY) throw Error("Operator confirmation requires a terminal");
  const terminal = createInterface({ input: process.stdin, output: process.stderr });
  try {
    const answer = await terminal.question(
      `Complete ${id} at ${commit} and notify ${qa}? Type handoff ${id} to confirm: `);
    if (answer !== "handoff " + id) throw Error("Handoff cancelled");
  } finally {
    terminal.close();
  }
  if (cleanHead() !== commit) throw Error("Checkout changed during confirmation");
  return api("/tasks/update", { ...scope, id, from: dev, expect: build.event_id,
    status: "complete", note: "Local confirmation for " + arg, evidence: "git:" + commit });
}

run(process.argv.slice(2)).then(result => console.log(JSON.stringify(result, null, 2)))
  .catch(error => { console.error(error.message); process.exitCode = 1; });
