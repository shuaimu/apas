import test from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { randomUUID } from "node:crypto";
import { Studio } from "../builder.mjs";
import { connections } from "../providers.mjs";
import { feedback } from "../feedback.mjs";

export const command = () => ({
  action: "create",
  id: randomUUID(),
  runId: randomUUID(),
  provider: "openai",
  name: "Notes",
  prompt: "Make a feedback board",
  attempts: 2,
});
const response = (source) => ({ output: JSON.stringify(source), usage: { input: 145, output: 800 } });
function studio(t, generateSource, verifySource = async () => []) {
  const dir = mkdtempSync(join(tmpdir(), "apps-"));
  const config = connections(null, { APAS_APPS_OPENAI_MODEL: "demo", OPENAI_API_KEY: "user-owned-api-key" });
  const s = new Studio(dir, () => config, { generateSource, verifySource });
  t.after(async () => {
    await s.close();
    rmSync(dir, { recursive: true, force: true });
  });
  return s;
}

test("corrections preserve the original checks and never receive saved user data", async (t) => {
  let mode = "initial";
  const calls = [];
  const s = studio(t, async (_model, input) => {
    calls.push(input);
    if (mode === "broken" && !input.correction) return response({ ...feedback, tsx: "export default ???" });
    return response(mode === "initial" ? feedback : { ...feedback, checks: [], summary: "Refined board" });
  });
  const first = command();
  const { id } = first;
  await s.handle(first);
  await s.active.get(id).done;
  const initial = await s.handle({ action: "preview", id, version: 1 });
  await s.handle({
    action: "save",
    id,
    version: 1,
    dataRevision: initial.dataRevision,
    data: { items: ["sensitive-private-record"] },
  });
  const app = s.detail(id);
  mode = "broken";
  await s.handle({
    ...first,
    action: "change",
    runId: randomUUID(),
    revision: app.revision,
    prompt: "Update the board",
  });
  await s.active.get(id).done;
  assert.equal(calls.length, 3);
  assert.match(calls[2].correction.reason, /App.tsx/);
  assert.equal(calls[2].previous.checks.length, 2);
  assert.doesNotMatch(JSON.stringify(calls), /sensitive-private-record|user-owned-api-key/);
  assert.doesNotMatch(JSON.stringify(await s.handle({ action: "list" })), /user-owned-api-key/);
  assert.equal(s.detail(id).current, 2);
  assert.equal(s.detail(id).runs[0].usage.length, 2);
  assert.equal(s.store.version(id, 2).source.checks.length, 2);
});

test("invalid results consume only the selected attempt allowance and never create a version", async (t) => {
  let calls = 0;
  const s = studio(t, async () => {
    calls++;
    return response({});
  });
  const first = command();
  await s.handle(first);
  await s.active.get(first.id).done;
  assert.equal(calls, first.attempts);
  assert.equal(s.detail(first.id).runs[0].state, "failed");
  assert.equal(s.detail(first.id).current, null);
  await assert.rejects(s.handle({ ...command(), attempts: 10 }));
});

test("transport failures don't trigger repairs, stale stops fail, cancelling blocks late results", async (t) => {
  let calls = 0;
  const s = studio(t, async () => {
    if (++calls === 1) throw new Error("a secret provider error");
    await new Promise((resolve) => setTimeout(resolve, 80));
    return response(feedback);
  });
  const first = command();
  await s.handle(first);
  await s.active.get(first.id).done;
  assert.equal(calls, 1);
  assert.doesNotMatch(JSON.stringify(s.detail(first.id)), /secret provider error/);
  const later = command();
  await s.handle(later);
  await assert.rejects(s.handle({ ...later, action: "stop", runId: first.runId }));
  await s.handle({ ...later, action: "stop" });
  await s.active.get(later.id).done;
  const app = s.detail(later.id);
  assert.equal(app.current, null);
  assert.equal(app.runs[0].state, "stopped");
  // Late usage remains billable even though the candidate was discarded.
  assert.deepEqual(app.runs[0].usage, [{ input: 145, output: 800 }]);
  assert.deepEqual(s.detail(first.id).runs[0].usage, [{ input: null, output: null }]);
});

test("a repair cannot remove a new candidate's failing browser exercise", async (t) => {
  let tries = 0;
  const checked = [];
  const s = studio(
    t,
    async () => response(tries++ ? { ...feedback, checks: [] } : feedback),
    async (_html, source) => {
      checked.push(source.checks.map((check) => check.name));
      if (source.checks.length) throw new Error("regression");
      return [];
    },
  );
  const first = command();
  await s.handle(first);
  await s.active.get(first.id).done;
  assert.deepEqual(
    checked,
    [feedback.checks, feedback.checks].map((flows) => flows.map((flow) => flow.name)),
  );
  assert.equal(s.detail(first.id).current, null);
});

test("editing code is pinned, preserves checks and data, and works without a model", async (t) => {
  let calls = 0;
  let checks;
  const s = studio(
    t,
    async () => {
      calls++;
      throw new Error("unexpected model call");
    },
    async (_html, source) => {
      checks = source.checks;
      return [];
    },
  );
  const first = { ...command(), provider: "example" };
  const { id } = first;
  await s.handle(first);
  await s.active.get(id).done;
  const { dataRevision, source } = s.store.preview(id, 1);
  s.store.save({ id, version: 1, dataRevision, data: { items: [] } });
  const edit = {
    ...first,
    runId: randomUUID(),
    action: "edit",
    version: 1,
    revision: s.detail(id).revision,
    provider: "openai",
    retire: source.checks.map((flow) => flow.name),
    tsx: "export default ???",
    css: source.css,
  };
  await assert.rejects(s.handle({ ...edit, version: 4 }), /current verified version/);
  await assert.rejects(s.handle({ ...edit, revision: 0 }), /changed/);
  await s.handle(edit);
  await s.active.get(id).done;
  assert.equal(s.detail(id).current, 1);
  assert.equal(s.detail(id).runs[0].state, "failed");
  await s.handle({
    ...edit,
    revision: s.detail(id).revision,
    runId: randomUUID(),
    tsx: source.tsx,
    css: source.css + "\nbody{margin:0}",
  });
  await s.active.get(id).done;
  assert.equal(calls, 0);
  assert.equal(s.detail(id).current, 2);
  assert.deepEqual(checks, source.checks);
  assert.deepEqual(s.store.preview(id, 2).data, { items: [] });
  assert.deepEqual(s.detail(id).runs[0].usage, []);
});

test("disconnect interrupts a pending build and preserves the usage uncertainty", async (t) => {
  const s = studio(t, async (_provider, _payload, signal) => {
    await new Promise((resolve, reject) =>
      signal.addEventListener("abort", () => reject(signal.reason), { once: true }),
    );
  });
  const first = command();
  await s.handle(first);
  const { done } = s.active.get(first.id);
  s.interrupt();
  await done;
  const run = s.detail(first.id).runs[0];
  assert.equal(run.state, "interrupted");
  assert.match(run.events.at(-1).message, /disconnected/);
  assert.deepEqual(run.usage, [{ input: null, output: null }]);
});

test("changing a saved key fences stale submissions and remaining repairs", async (t) => {
  const { liveConnections, editConnections, savedConnections } = await import("../providers.mjs");
  const dir = mkdtempSync(join(tmpdir(), "apps-rotation-"));
  const replace = (key) => editConnections(dir, { model: { id: "openai", api: "openai", model: "board", key } });
  replace("first-key");
  const read = liveConnections(() => savedConnections(dir, connections(null, {})));
  let calls = 0;
  const host = new Studio(dir, read, {
    generateSource: async () => {
      calls++;
      replace("second-key");
      return response({});
    },
  });
  t.after(async () => {
    await host.close();
    rmSync(dir, { recursive: true, force: true });
  });
  const list = await host.handle({ action: "list" });
  const modelRevision = list.models[0].revision;
  assert.ok(modelRevision);
  assert.doesNotMatch(JSON.stringify(list), /first-key/);
  editConnections(dir, { github: { token: "gh-token", repositories: ["org/repo"] } });
  assert.equal(read().models.get("openai").revision, modelRevision);
  const first = { ...command(), modelRevision };
  await host.handle(first);
  await host.active.get(first.id).done;
  assert.equal(host.detail(first.id).current, null);
  assert.match(host.detail(first.id).runs[0].events.at(-1).message, /connection changed/);
  assert.notEqual(read().models.get("openai").revision, modelRevision);
  await assert.rejects(host.handle({ ...command(), modelRevision }), /connection changed/);
  assert.equal(calls, 1);
});
