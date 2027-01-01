import { test } from "node:test";
import assert from "node:assert/strict";
import { execFileSync, spawn, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

async function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "switchboard-jam-"));
  const repo = join(dir, "clean repo");
  execFileSync("git", ["clone", "-q", "--no-hardlinks", ".", repo]);
  const probe = createServer().listen(0, "127.0.0.1");
  await new Promise((resolve) => probe.once("listening", resolve));
  const bind = "127.0.0.1:" + probe.address().port;
  await new Promise((resolve) => probe.close(resolve));
  const url = "http://" + bind;
  const binary = resolve("target/debug/switchboard");
  const hub = spawn(binary, ["serve", "--bind", bind], { cwd: dir });
  t.after(async () => {
    if (hub.exitCode === null && hub.signalCode === null) {
      const stopped = new Promise((resolve) => hub.once("exit", resolve));
      hub.kill();
      await stopped;
    }
    rmSync(dir, { recursive: true, force: true });
  });
  for (let i = 0; i < 100; i++) {
    if (await fetch(url + "/health").catch(() => null)) break;
    await delay(25);
  }
  assert.equal(hub.exitCode, null);
  const cli = (...args) => JSON.parse(execFileSync(binary, ["--server", url, ...args]));
  const jam = (...args) =>
    spawnSync(process.execPath, [resolve("scripts/jam.mjs"), ...args], {
      cwd: repo,
      encoding: "utf8",
      timeout: 8000,
      env: { ...process.env, SWITCHBOARD_SERVER: url },
    });
  return { repo, cli, jam };
}

test("plan gives implementation and dependent verification distinct owners", async (t) => {
  const { cli, jam } = await fixture(t);
  const plan = jam("plan", "sample", "Fixture");
  assert.equal(plan.status, 0, plan.stderr);
  assert.equal(jam("plan", "sample", "Conflicting title").status, 1);
  const tasks = cli("task", "list", "game-jam", "--thread", "playtest");
  assert.equal(tasks.length, 2);
  assert.equal(tasks.find((x) => x.id === "sample").owner, "agent.codex.fedora");
  const qa = tasks.find((x) => x.id === "sample.windows");
  assert.equal(qa.owner, "agent.codex.windows");
  assert.deepEqual(qa.depends_on, ["sample"]);
});

test("handoff requires review, clean pinned HEAD and interactive operator confirmation", async (t) => {
  const { cli, jam, repo } = await fixture(t);
  let [build] = JSON.parse(jam("plan", "check", "Fixture").stdout);
  assert.equal(jam("request", "check").status, 1);
  const update = (status, ...args) =>
    cli(
      "task",
      "update",
      "game-jam",
      "check",
      "--thread",
      "playtest",
      "--from",
      build.owner,
      "--expect",
      build.event_id,
      "--status",
      status,
      ...args,
    );
  for (const state of ["accepted", "working", "review"]) build = update(state);
  const sha = execFileSync("git", ["rev-parse", "HEAD"], { cwd: repo, encoding: "utf8" }).trim();
  const request = JSON.parse(jam("request", "check").stdout);
  assert.equal(request.type, "approval_request");
  assert.equal(request.body.commit, sha);
  assert.equal(request.body.revision, build.event_id);
  assert.match(jam("release", "check", request.id).stderr, /terminal/);
  assert.equal(cli("task", "list", "game-jam")[0].status, "review");
  build = update("working");
  build = update("review");
  assert.match(jam("release", "check", request.id).stderr, /stale/i);
  const dirty = join(repo, "untracked");
  writeFileSync(dirty, "test");
  assert.match(jam("request", "check").stderr, /clean/i);
  rmSync(dirty);
  build = update("complete", "--evidence", "git:" + sha);
  assert.equal(JSON.parse(jam("check", "check").stdout).commit, sha);
  writeFileSync(dirty, "test");
  assert.match(jam("check", "check").stderr, /clean/i);
});
