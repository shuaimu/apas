import test from "node:test";
import assert from "node:assert/strict";
import { writeFileSync, mkdtempSync, rmSync, symlinkSync, chmodSync } from "node:fs";
import { join } from "node:path";
import { tmpdir } from "node:os";
import { connections, generate, MAX_OUTPUT } from "../providers.mjs";

const env = {
  APAS_APPS_LOCAL_MODEL: "local-model",
  APAS_APPS_OPENAI_MODEL: "test-1",
  OPENAI_API_KEY: "owner-key",
  APAS_APPS_ANTHROPIC_MODEL: "test-2",
  ANTHROPIC_API_KEY: "another-key",
};
test("only explicit host model connections and loopback local endpoints are admitted", () => {
  assert.equal(connections(null, { OPENAI_API_KEY: "unselected" }).models.size, 0);
  for (const url of [
    "https://other.example/v1/chat/completions",
    "http://127.0.0.1@example.org/v1/chat/completions",
    "http://127.0.0.1/admin",
    "http://127.0.0.1/v1/chat/completions?key=token",
  ]) {
    assert.throws(() => connections(null, { ...env, APAS_APPS_LOCAL_URL: url }));
  }
  assert.throws(() => connections(null, { APAS_APPS_REPOS: "me/../me", APAS_APPS_GITHUB_TOKEN: "key" }));
});

test("a connections file must be private and cannot be a symlink", (t) => {
  const dir = mkdtempSync(join(tmpdir(), "apps-"));
  t.after(() => rmSync(dir, { recursive: true, force: true }));
  const path = join(dir, "owner.json");
  writeFileSync(path, JSON.stringify({ models: [{ id: "a", api: "openai", model: "demo", key: "demo-key" }] }), {
    mode: 0o600,
  });
  assert.equal(connections(path).models.get("a").model, "demo");
  symlinkSync(path, path + ".link");
  assert.throws(() => connections(path + ".link"));
  chmodSync(path, 0o640);
  assert.throws(() => connections(path));
});

test("provider requests have a limited output, route credentials explicitly and retain unknown usage", async () => {
  const { models } = connections(null, env);
  for (const provider of models.values()) {
    const { output, usage } = await generate(
      provider,
      { request: "make notes" },
      AbortSignal.timeout(5000),
      async (url, options) => {
        const body = JSON.parse(options.body);
        assert.equal(body.model, provider.model);
        assert.equal(options.redirect, "error");
        assert.equal(body.max_tokens ?? body.max_output_tokens, MAX_OUTPUT);
        assert.equal(body.tools, undefined);
        assert.ok(!options.body.includes("owner-key"));
        if (provider.api === "openai") {
          assert.equal(url, "https://api.openai.com/v1/responses");
          assert.equal(options.headers.Authorization, "Bearer owner-key");
          assert.equal(body.store, false);
          return Response.json({
            output: [{ type: "reasoning" }, { type: "message", content: [{ type: "output_text", text: "hi" }] }],
            usage: { input_tokens: 17 },
          });
        }
        if (provider.api === "anthropic") {
          assert.equal(url, "https://api.anthropic.com/v1/messages");
          assert.equal(options.headers["x-api-key"], "another-key");
          return Response.json({ content: [{ type: "text", text: "hi" }], usage: { input_tokens: 17 } });
        }
        assert.equal(options.headers.Authorization, undefined);
        return Response.json({ choices: [{ message: { content: "hi" } }], usage: { prompt_tokens: 17 } });
      },
    );
    assert.equal(output, "hi");
    assert.deepEqual(usage, { input: 17, output: null });
  }
  await assert.rejects(
    generate(
      models.get("openai"),
      {},
      AbortSignal.timeout(1000),
      async () => new Response("owner-key", { status: 401 }),
    ),
    (error) => !error.message.includes("owner-key") && error.message.includes("401"),
  );
});

test("a saved connection is local to one owner, private and removable", async (t) => {
  const { editConnections, savedConnections } = await import("../providers.mjs");
  const a = mkdtempSync(join(tmpdir(), "owner-"));
  const b = mkdtempSync(join(tmpdir(), "other-"));
  t.after(() => {
    for (const path of [a, b]) rmSync(path, { recursive: true, force: true });
  });
  const empty = connections(null, {});
  editConnections(a, { model: { api: "openai", model: "test", id: "my-model", key: "user-key" } });
  editConnections(a, { github: { token: "repo-token", repositories: ["owner/repo"] } });
  assert.equal(savedConnections(a, empty).models.size, 1);
  assert.equal(savedConnections(b, empty).models.size, 0);
  assert.equal(savedConnections(a, empty).github.token, "repo-token");
  assert.throws(() => editConnections(a, { github: { repositories: ["other/repo"] } }));
  assert.equal(savedConnections(a, empty).github.token, "repo-token");
  editConnections(a, { remove: "my-model" });
  editConnections(a, { remove: "github" });
  assert.equal(savedConnections(a, empty).models.size, 0);
  assert.equal(savedConnections(a, empty).github, undefined);
});
