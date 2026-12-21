import { test } from "node:test";
import assert from "node:assert/strict";
import { verify, flows } from "../verify.mjs";
import { compile } from "../compile.mjs";
import { feedback } from "../feedback.mjs";

test("the real portable UI supports keyboard entry, filtering and persistence on both sizes", async () => {
  const source = { ...feedback, checks: flows(feedback.checks) };
  const html = await compile(source);
  assert.match(html, /default-src 'none'/);
  assert.doesNotMatch(html, /data:.*<script src=/);
  const proof = await verify(html, source, AbortSignal.timeout(70000));
  assert.deepEqual(
    proof.map((item) => item.width),
    [1280, 375],
  );
  for (const item of proof) {
    assert.ok(item.image.length > 1000);
    assert.deepEqual(
      item.results,
      source.checks.map((flow) => flow.name),
    );
  }
});

test("an import of a host file cannot be resolved or run in Node", async () => {
  const source = { ...feedback, tsx: "import secret from '/etc/hostname'; export default () => <p>{secret}</p>" };
  const html = await compile(source);
  await assert.rejects(verify(html, source, AbortSignal.timeout(70000)), /Unsupported import/);
});

test("acceptance flows accept only a finite set of actions and require an assertion", () => {
  for (const steps of [
    [],
    [
      { type: "eval", label: "x" },
      { type: "see", label: "x" },
    ],
    [{ type: "fill", label: "Action", value: "Yes" }, { type: "reload" }],
  ]) {
    assert.throws(() => flows([{ name: "X", steps }]));
  }
});

test("browser isolation blocks navigations and keeps parent storage outside app code", async (t) => {
  const { chromium } = await import("playwright");
  const { attach } = await import("../preview.mjs");
  const browser = await chromium.launch({ chromiumSandbox: true });
  t.after(() => browser.close());
  const page = await browser.newPage({ serviceWorkers: "block" });
  const requests = [];
  await page.route("**/*", (route) => {
    requests.push(route.request().url());
    return route.abort();
  });
  const source = {
    tsx: `export default function App() {
      let message = "unprotected";
      try { parent.parent.localStorage.getItem("account"); } catch { message = "isolated" }
      return <button onClick={()=> { location.href="https://example.test/deny"; }}>{message}</button>
    }`,
    css: `/* </script><script>bad()</script> */ button{color:blue}`,
  };
  const html = await compile(source);
  await page.setContent("<iframe></iframe>");
  await page.addScriptTag({ content: "window.attach = " + attach.toString() });
  await page.evaluate(
    (html) =>
      window.attach(
        document.querySelector("iframe"),
        html,
        {},
        () => {},
        () => {},
      ),
    html,
  );
  const button = page.frameLocator("iframe").frameLocator("iframe").getByRole("button", { name: "isolated" });
  const blocked = page.waitForEvent("console", {
    predicate: (msg) => msg.text().includes("frame-src"),
    timeout: 5000,
  });
  await button.click({ timeout: 5000 });
  await blocked;
  assert.deepEqual(requests, []);
});
