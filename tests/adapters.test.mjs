import { test } from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const event = {
  id: "evt_000000000042", seq: 42, type: "task", room_id: "demo", thread_id: "pr",
  sender: { id: "agent.a" }, target: { kind: "agent", id: "agent.b" },
  body: { text: 'literal "$HOME" $(echo hello)\n--thread wrong' },
};

// Deliberately exclude real agent programs from PATH.
function invoke(t, runtime, pending = 0, resumeWarning = false) {
  const dir = mkdtempSync(join(tmpdir(), "switchboard-adapter-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const log = join(dir, "calls");
  writeFileSync(join(dir, runtime), `#!${process.execPath}
    const fs = require("node:fs");
    const args = process.argv.slice(2);
    const stdin = args.at(-1) === "-" ? fs.readFileSync(0, "utf8") : null;
    fs.appendFileSync(process.env.LOG, JSON.stringify({args, stdin}) + "\\n");
    if (args[0] === "queue" && ${resumeWarning}) console.error("queued but could not resume: active writer");
    if (args[1] === "show") console.log(JSON.stringify({
      thread: { threadId: "session-1", pendingRequestCount: ${pending} }
    }));
  `, { mode: 0o700 });
  const result = spawnSync(process.execPath, [resolve("adapters/wake.mjs"), runtime, "session-1"], {
    input: JSON.stringify(event), env: { PATH: dir, LOG: log }, encoding: "utf8", timeout: 5000,
  });
  assert.equal(result.status, pending ? 1 : 0, result.stderr);
  if (resumeWarning) assert.match(result.stderr, /queued but could not resume: active writer/);
  return readFileSync(log, "utf8").trim().split("\n").map(line => JSON.parse(line));
}

for (const [runtime, args] of [
  ["codex", ["queue", "--thread", "session-1", "--resume", "--message"]],
  ["opencode", ["run", "--session", "session-1"]],
  ["t3", ["thread", "send", "session-1"]],
]) {
  test(runtime + " keeps event content separate from routing", (t) => {
    const calls = invoke(t, runtime);
    const call = calls.at(-1);
    assert.deepEqual(call.args.slice(0, -1), args);
    const prompt = call.stdin ?? call.args.at(-1);
    const data = JSON.parse(prompt.split("\n").at(-1));
    assert.equal(data.id, event.id);
    assert.equal(data.thread_id, event.thread_id);
    assert.deepEqual(data.body, event.body);
  });
}

test("Codex resume warning stays visible without a second enqueue", (t) => {
  const calls = invoke(t, "codex", 0, true);
  assert.equal(calls.length, 1);
  assert.equal(calls[0].args[0], "queue");
  assert.ok(calls[0].args.includes("--resume"));
});

test("T3 with a pending request never receives send", (t) => {
  const calls = invoke(t, "t3", 1);
  assert.deepEqual(calls.map(c => c.args[1]), ["show"]);
});

test("Pi emits custom follow-ups only in the subscribed session", { timeout: 5000 }, async (t) => {
  const { default: extension } = await import("../adapters/pi.js");
  const dir = mkdtempSync(join(tmpdir(), "switchboard-pi-"));
  const bin = join(dir, "switchboard");
  writeFileSync(bin, `#!${process.execPath}
    const event = ${JSON.stringify(event)};
    event.body.text += "\\u2028more";
    console.log(JSON.stringify(event));
    setInterval(() => {}, 1000);
  `, { mode: 0o700 });
  const previous = process.env.SWITCHBOARD_BIN;
  process.env.SWITCHBOARD_BIN = bin;
  let subscribe, shutdown;
  const { promise, resolve, reject } = Promise.withResolvers();
  extension({
    registerCommand(name, command) {
      assert.equal(name, "switchboard");
      subscribe = command.handler;
    },
    on(name, fn) {
      assert.equal(name, "session_shutdown");
      shutdown = fn;
    },
    sendMessage(msg, options) { resolve({ msg, options }); },
  });
  t.after(() => {
    shutdown();
    if (previous === undefined) delete process.env.SWITCHBOARD_BIN;
    else process.env.SWITCHBOARD_BIN = previous;
    rmSync(dir, { recursive: true, force: true });
  });
  subscribe("agent.b demo", { cwd: dir, ui: { notify: text => reject(new Error(text)) } });
  const { msg, options } = await promise;
  assert.deepEqual(options, { triggerTurn: true, deliverAs: "followUp" });
  assert.equal(msg.details.eventId, event.id);
  assert.equal(msg.customType, "switchboard");
  assert.ok(msg.content.includes("\u2028more"));
});

test("Pi forwards the scoped receiver budget once per subscription", { timeout: 5000 }, async (t) => {
  const { default: extension } = await import("../adapters/pi.js");
  const dir = mkdtempSync(join(tmpdir(), "switchboard-pi-budget-"));
  const bin = join(dir, "switchboard");
  writeFileSync(bin, `#!${process.execPath}
    console.log(JSON.stringify({ ...${JSON.stringify(event)}, body: { args: process.argv.slice(2) } }));
  `, { mode: 0o700 });
  const saved = Object.fromEntries(Object.entries(process.env).filter(([key]) => key.startsWith("SWITCHBOARD_")));
  const { promise, resolve } = Promise.withResolvers();
  let subscribe, shutdown;
  t.after(() => {
    shutdown?.();
    for (const key of Object.keys(process.env)) if (key.startsWith("SWITCHBOARD_")) delete process.env[key];
    Object.assign(process.env, saved);
    rmSync(dir, { recursive: true, force: true });
  });
  for (const key of Object.keys(process.env)) if (key.startsWith("SWITCHBOARD_")) delete process.env[key];
  Object.assign(process.env, {
    SWITCHBOARD_BIN: bin, SWITCHBOARD_CURSOR: "progress", SWITCHBOARD_THREAD: "pr",
    SWITCHBOARD_ATTEMPT_LIMIT: "3", SWITCHBOARD_MAX_WAKES: "1",
  });
  extension({
    registerCommand(_, command) { subscribe = command.handler; },
    on(_, fn) { shutdown = fn; },
    sendMessage(msg) { resolve(JSON.parse(msg.content.split("\n").at(-1)).body.args); },
  });
  subscribe("agent.b demo", { cwd: dir, ui: { notify() {} } });
  const args = await promise;
  for (const [name, value] of [["--thread","pr"], ["--attempt-limit","3"], ["--max-wakes","1"], ["--cursor","progress"]]) {
    assert.equal(args.filter(arg => arg === name).length, 1, name);
    assert.equal(args[args.indexOf(name)+1], value);
  }
});

test("Codex notification uses the selected desktop binary and keeps message text out of the prompt", t => {
  const dir = mkdtempSync(join(tmpdir(), "switchboard-desktop-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const binary = join(dir, "Desktop Codex");
  writeFileSync(binary, `#!${process.execPath}
    console.log(JSON.stringify(process.argv.slice(2)));
  `, {mode:0o700});
  const result = spawnSync(process.execPath, [resolve("adapters/wake.mjs"), "codex-notify", "session-1"], {
    input: JSON.stringify(event), env: { PATH:dir, SWITCHBOARD_CODEX_BIN:binary }, encoding:"utf8",timeout:5000,
  });
  assert.equal(result.status,0,result.stderr);
  const args = JSON.parse(result.stdout);
  assert.deepEqual(args.slice(0,-1),["queue","--thread","session-1","--resume","--message"]);
  assert.match(args.at(-1), /evt_000000000042/);
  assert.match(args.at(-1), /seen/);
  assert.doesNotMatch(args.at(-1),/HOME|wrong/);
});
