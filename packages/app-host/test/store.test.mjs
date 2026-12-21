import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync } from "node:fs";
import { randomUUID } from "node:crypto";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { Store } from "../store.mjs";

const create = () => ({
  action: "create",
  id: randomUUID(),
  runId: randomUUID(),
  name: "Notes",
  prompt: "Take notes",
  attempts: 2,
});
const candidate = { source: { summary: "Notes", seed: { items: [] } }, proof: {}, html: "<main>Notes</main>" };
function fixture(t) {
  const dir = mkdtempSync(join(tmpdir(), "apps-"));
  t.after(() => rmSync(dir, { force: true, recursive: true }));
  return dir;
}

test("the store serializes changes and retains only verified candidates as versions", (t) => {
  const store = new Store(fixture(t));
  t.after(() => store.close());
  const command = create();
  const { id } = command;
  const run = store.start(command, "example");
  assert.throws(() => store.start(command, "example"), /already received/);
  const change = () => ({ ...command, action: "change", runId: randomUUID(), revision: store.app(id).revision });
  assert.throws(() => store.start(change(), "example"), /already running/);
  store.finish(run, "ready", "ok", candidate);
  const initial = store.preview(id, 1);
  assert.deepEqual(initial.data, { items: [] });
  const save = { id, version: 1, dataRevision: initial.dataRevision, data: { items: ["Book flights"] } };
  store.save(save);
  assert.throws(() => store.save(save), /another screen/);
  const staleChange = change();
  store.finish(store.start(change(), "example"), "failed", "Expected failure");
  assert.equal(store.app(id).current, 1);
  assert.throws(() => store.start(staleChange, "example"), /changed/);
  store.finish(store.start(change(), "example"), "ready", "ok", candidate);
  const detail = store.detail(id);
  assert.equal(detail.versions.length, 2);
  assert.equal(detail.runs.length, 3);
  assert.equal(store.preview(id, 1).readOnly, true);
  store.restore({ id, version: 1, revision: detail.revision });
  assert.deepEqual(store.preview(id, 1).data, { items: ["Book flights"] });
  assert.throws(() => store.save({ ...save, dataRevision: initial.dataRevision + 1 }), /another screen/);
});

test("a restart records unfinished work once and preserves release ambiguity", (t) => {
  const dir = fixture(t);
  let store = new Store(dir);
  const command = create();
  const { id } = command;
  store.finish(store.start(command, "example"), "ready", "ok", candidate);
  store.start({ ...command, action: "change", runId: randomUUID(), revision: store.app(id).revision }, "example");
  store.reservePublication(store.version(id, 1), "org/demo", "apas/test");
  store.close();
  store = new Store(dir);
  const app = store.detail(id);
  assert.equal(app.active, null);
  assert.equal(app.runs[0].state, "interrupted");
  assert.equal(app.publications[0].state, "uncertain");
  assert.throws(() => store.reservePublication(store.version(id, 1), "org/demo", "another"), /already requested/);
  store.close();
});
