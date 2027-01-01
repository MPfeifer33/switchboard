// Optional browser regression check. Run from the checkout after cargo build.
// Supply Playwright on NODE_PATH and optionally CHROMIUM_PATH. No live DB or agents.
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import { once } from 'node:events';
import { mkdtempSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const { chromium } = createRequire(import.meta.url)('playwright');
const binary = resolve('target/debug/switchboard');
const cwd = mkdtempSync(join(tmpdir(), 'switchboard-work-'));
const options = { cwd, encoding: 'utf8', timeout: 6000 };
const store = (...args) => JSON.parse(execFileSync(binary, ['--transport', 'store', ...args], options));
const assign = (id, agent, title, ...deps) => store('task', 'assign', 'ops', id, '--thread', 'trial',
  '--from', 'agent.lead', '--owner', agent, '--title', title, ...deps);
const advance = (task, status, ...extra) => store('task', 'update', 'ops', task.id, '--thread', 'trial',
  '--from', task.owner, '--expect', task.event_id, '--status', status, ...extra);

let browser, service;
try {
  let build = assign('build', 'agent.dev', 'Build the package');
  assign('qa', 'agent.qa', 'Test <img src=x>', '--depends-on', 'build');
  for (const step of ['accepted', 'working']) build = advance(build, step);
  const scope = store('scope', 'issue', 'ops', '--agent', 'agent.dev', '--thread', 'trial',
    '--action', 'test', '--expires-at', new Date(Date.now() + 3600000).toISOString());

  const port = createServer().listen(0, '127.0.0.1');
  await once(port, 'listening');
  const addr = '127.0.0.1:' + port.address().port;
  await new Promise(resolve => port.close(resolve));
  service = spawn(binary, ['--db', join(cwd, '.switchboard/switchboard.sqlite'), 'serve', '--bind', addr],
    { cwd, stdio: ['ignore', 'ignore', 'pipe'] });
  await once(service.stderr, 'data');
  const url = 'http://' + addr;
  const health = await (await fetch(url + '/health')).json();
  assert.equal(health.db_path, join(cwd, '.switchboard/switchboard.sqlite'));

  browser = await chromium.launch({ executablePath: process.env.CHROMIUM_PATH });
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.setDefaultTimeout(5000);
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(url);
  await page.getByRole('button', { name: 'Work', exact: true }).click();
  const board = page.locator('#work');
  await board.getByText('Waiting for build').waitFor();
  const cp = store('task', 'checkpoint', 'ops', build.id, '--thread', 'trial',
    '--from', build.owner, '--expect', build.event_id, '--committed', 'archive <img src=x>',
    '--replay-policy', 'Validate the existing archive', '--holds', 'No publication',
    '--verify-with', 'Compare hashes');
  await board.getByText('Replay · Validate the existing archive').waitFor();
  await board.getByText('Check · Compare hashes').waitFor();
  await board.getByText('Holds · No publication').waitFor();
  assert.equal(await board.locator('img').count(), 0);
  build = advance(build, 'review', '--checkpoint', cp.event_id);
  await board.getByText('Recheck prior holds · No publication').waitFor();
  assert.equal(await board.getByText('Replay · Validate the existing archive').count(), 0);
  await page.selectOption('#work-owner', 'agent.qa');
  assert.equal(await board.getByText('Build the package').count(), 0);
  build = advance(build, 'complete', '--evidence', 'Test package ready');
  await board.getByText('Waiting for build').waitFor({ state: 'detached' });
  await board.getByText('Test <img src=x>').waitFor();
  await board.getByText('queued', { exact: true }).waitFor();
  const handoff = store('events', 'ops', '--thread', 'trial').find(e => e.type === 'handoff');
  store('delivered', handoff.id, '--from', 'agent.qa');
  await board.getByText('delivered', { exact: true }).waitFor();
  store('seen', handoff.id, '--from', 'agent.qa');
  await board.getByText('seen', { exact: true }).waitFor();
  await page.selectOption('#work-owner', '');
  await board.locator('summary').click();
  await board.getByText('completed', {exact:true}).waitFor();
  store('task', 'verify', 'ops', 'build', '--thread','trial', '--from', 'agent.qa',
    '--expect', build.event_id, '--evidence', 'Windows passed');
  await board.getByText('verified', {exact:true}).waitFor();
  await board.getByText(/agent.qa.*Windows passed/).waitFor();
  store('scope', 'revoke', 'ops', '--thread', 'trial', '--id', scope.id);
  await board.getByText('revoked', { exact: true }).waitFor();
  await page.setViewportSize({ width: 390, height: 844 });
  assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  assert.ok(await board.evaluate(node => node.scrollWidth <= node.clientWidth));

  await page.route('**/board?*', route => route.fulfill({ status: 503 }));
  await page.locator('#work-refresh').press('Enter');
  await board.getByText(/Room work unavailable/).waitFor();
  assert.equal(await board.getByText('Test <img src=x>').count(), 0);
  await page.unroute('**/board?*');
  await page.evaluate(() => document.dispatchEvent(new Event('visibilitychange')));
  await board.getByText('Test <img src=x>').waitFor();
  await page.getByRole('button', { name: 'Feed', exact: true }).click();
  await page.locator('#text').waitFor();
  assert.deepEqual(errors, []);
  console.log('Work view passed desktop, mobile, live refresh, scope, filtering and recovery checks.');
} finally {
  await browser?.close();
  if (service && service.exitCode === null && !service.signalCode) {
    const exit = once(service, 'exit');
    service.kill();
    await exit;
  }
  rmSync(cwd, { recursive: true, force: true });
}
