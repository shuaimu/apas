import test from "node:test";
import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { unzipSync, strFromU8 } from "fflate";
import { Store } from "../store.mjs";
import { feedback } from "../feedback.mjs";
import { Delivery } from "../delivery.mjs";

function fixture(t, fetcher) {
  const dir = mkdtempSync(join(tmpdir(), "apps-"));
  const store = new Store(dir);
  const command = {
    action: "create",
    id: randomUUID(),
    runId: randomUUID(),
    name: "Test",
    prompt: "Build",
    attempts: 1,
  };
  const { id } = command;
  const run = store.start(command, "example");
  store.finish(run, "ready", "ok", { source: feedback, html: "verified", proof: [] });
  store.save({ id, version: 1, dataRevision: 1, data: { private: "user-record" } });
  let github = { token: "server-only", repositories: ["org/apps"], revision: "gh-1" };
  const delivery = new Delivery(dir, store, () => github, fetcher);
  t.after(async () => {
    await delivery.close();
    store.close();
    rmSync(dir, { recursive: true, force: true });
  });
  return {
    delivery,
    store,
    rotate() {
      github = { ...github, token: "replacement", revision: "gh-2" };
    },
    request: {
      id,
      version: 1,
      revision: store.app(id).revision,
      confirm: 1,
      repository: "org/apps",
      githubRevision: "gh-1",
    },
  };
}

test("export only includes checked source, a portable runtime and synthetic records", async (t) => {
  const { delivery, request } = fixture(t);
  const { zip } = await delivery.handle({ ...request, action: "export" });
  const files = unzipSync(Buffer.from(zip, "base64"));
  for (const name of [
    "server.mjs",
    "seed.json",
    "app.html",
    "App.tsx",
    "styles.css",
    "README.md",
    "preview.mjs",
    "compile.mjs",
  ]) {
    assert.ok(files[name].length);
  }
  assert.equal(strFromU8(files["app.html"]), "verified");
  for (const file of Object.values(files)) assert.doesNotMatch(strFromU8(file), /server-only|user-record/);
});

test("deployment needs approval, rejects missing credentials and stale data and never shares preview records", async (t) => {
  const { delivery, request, store } = fixture(t);
  const start = { ...request, action: "deploy" };
  await assert.rejects(delivery.handle({ ...start, confirm: 2 }));
  await assert.rejects(delivery.handle({ ...start, revision: 0 }));
  const running = await delivery.handle(start);
  assert.equal(running.url, undefined);
  assert.equal(delivery.current(request.id).url, undefined);
  const reveal = (release) => delivery.handle({ ...request, action: "deployment_link", release: release.id });
  const { url } = await reveal(running);
  const { origin, hash } = new URL(url);
  assert.equal(new URL(url).hostname, "127.0.0.1");
  const headers = { Authorization: "Bearer " + hash.slice(1), "content-type": "application/json" };
  assert.equal((await fetch(origin + "/app")).status, 401);
  assert.equal(
    (await fetch(origin + "/app", { headers: { ...headers, origin: "https://other.invalid" } })).status,
    403,
  );
  const state = await (await fetch(origin + "/app", { headers })).json();
  assert.deepEqual(state.data, feedback.seed);
  const write = { method: "PUT", headers, body: JSON.stringify({ revision: state.revision, data: { rows: 2 } }) };
  assert.equal((await fetch(origin + "/app", write)).status, 200);
  assert.equal((await fetch(origin + "/app", write)).status, 409);
  assert.equal(store.preview(request.id, 1).data.private, "user-record");
  const stop = { ...request, action: "undeploy", release: running.id };
  await assert.rejects(delivery.handle({ ...stop, release: "stale" }));
  await delivery.handle(stop);
  await assert.rejects(fetch(origin + "/app", { headers }));
  const next = new URL((await reveal(await delivery.handle(start))).url);
  await assert.rejects(reveal(running), /deployment changed/);
  assert.notEqual(next.hash, hash);
  const data = await (
    await fetch(next.origin + "/app", { headers: { Authorization: "Bearer " + next.hash.slice(1) } })
  ).json();
  assert.equal(data.data.rows, 2);
});

test("GitHub rejects an outdated confirmation and stops between API calls on key rotation", async (t) => {
  let count = 0;
  const { delivery, request, rotate } = fixture(t, async () => {
    count++;
    rotate();
    return Response.json({ full_name: "org/apps", default_branch: "main" });
  });
  const publish = { ...request, action: "publish" };
  await assert.rejects(delivery.handle({ ...publish, githubRevision: "stale" }), /connection changed/);
  assert.equal(count, 0);
  await assert.rejects(delivery.handle(publish), /connection changed/);
  assert.equal(count, 1);
});

test("a disconnected host cannot send the next GitHub request", async (t) => {
  let calls = 0;
  const { delivery, request } = fixture(t, async () => {
    calls++;
    delivery.interrupt();
    return Response.json({ full_name: "org/apps", default_branch: "main" });
  });
  await assert.rejects(delivery.handle({ ...request, action: "publish" }), /interrupted/);
  assert.equal(calls, 1);
});

for (const lostReply of [false, true]) {
  test(
    "GitHub uses one new branch and a draft PR with " + (lostReply ? "a lost response" : "a confirmed response"),
    async (t) => {
      const requests = [];
      const parent = "1".repeat(40),
        baseTree = "2".repeat(40),
        tree = "3".repeat(40),
        sha = "4".repeat(40);
      const repository = { full_name: "org/apps", default_branch: "main" };
      let draft;
      const { store, delivery, request } = fixture(t, async (url, options) => {
        assert.equal(options.headers.Authorization, "Bearer server-only");
        assert.equal(options.redirect, "error");
        const prefix = "https://api.github.com/repos/org/apps";
        assert.ok(url.startsWith(prefix));
        const route = url.slice(prefix.length);
        const body = options.body && JSON.parse(options.body);
        requests.push({ route, body, method: options.method });
        if (!route) return Response.json(repository);
        if (route === "/git/ref/heads/main") return Response.json({ object: { sha: parent } });
        if (route === "/git/commits/" + parent) return Response.json({ tree: { sha: baseTree } });
        if (route === "/git/trees") {
          assert.equal(body.base_tree, baseTree);
          assert.ok(body.tree.every((entry) => entry.path.startsWith("apps/" + request.id + "/")));
          assert.doesNotMatch(options.body, /server-only|user-record/);
          return Response.json({ sha: tree });
        }
        if (route === "/git/commits") {
          assert.deepEqual(body.parents, [parent]);
          assert.equal(body.tree, tree);
          return Response.json({ sha });
        }
        if (route === "/git/refs") {
          assert.equal(body.sha, sha);
          assert.ok(body.ref.startsWith("refs/heads/apas/"));
          return Response.json({ ref: body.ref, object: { sha } });
        }
        if (route === "/pulls") {
          assert.equal(body.draft, true);
          assert.equal(body.base, "main");
          draft = {
            draft: true,
            number: 12,
            head: { ref: body.head, repo: repository, sha },
            base: { repo: repository, ref: body.base },
          };
          if (lostReply) throw new Error("network disconnected");
          return Response.json(draft);
        }
        if (route.startsWith("/pulls?")) return Response.json([draft]);
        throw new Error("unexpected API route");
      });
      const publish = { ...request, action: "publish" };
      await assert.rejects(delivery.handle({ ...publish, repository: "other/org" }));
      assert.equal(requests.length, 0);
      if (lostReply) {
        await assert.rejects(delivery.handle(publish), /unconfirmed/);
        assert.equal(store.detail(request.id).publications[0].state, "uncertain");
        await assert.rejects(delivery.handle(publish), /already requested/);
        await delivery.handle({ ...publish, reconcile: true });
      } else await delivery.handle(publish);
      await assert.rejects(delivery.handle(publish), /already requested/);
      assert.equal(store.detail(request.id).publications[0].url, "https://github.com/org/apps/pull/12");
      assert.deepEqual(
        requests.filter((r) => r.method === "POST").map((r) => r.route),
        ["/git/trees", "/git/commits", "/git/refs", "/pulls"],
      );
    },
  );
}
