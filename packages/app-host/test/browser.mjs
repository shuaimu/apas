// Run with a production APAS web build pointed at 127.0.0.1:APAS_TEST_PORT.
// See AGENTS.md for the local commands. All model calls go to the fixture.
import assert from "node:assert/strict";
import { writeFileSync, readFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { createInterface } from "node:readline";
import { chromium } from "playwright";
import { unzipSync } from "fflate";
import { startStack, eventually } from "./stack.mjs";

const web = new URL(process.env.APAS_TEST_WEB);
assert.equal(web.hostname, "127.0.0.1");
const stack = await startStack();
const { account, request } = stack;
let browser;
const errors = [];
const pages = [];
const snaps = process.env.APAS_TEST_SHOTS;
if (snaps) mkdirSync(snaps, { recursive: true });
const snap = async (page, name) => {
  if (snaps) await page.screenshot({ path: join(snaps, name + ".png"), timeout: 10000 });
};
const open = async (location, width, height, touch = false, dark = false) => {
  const page = await browser.newPage({
    viewport: { width, height },
    hasTouch: touch,
    isMobile: touch,
    colorScheme: dark ? "dark" : "light",
  });
  pages.push(page);
  page.setDefaultTimeout(15000);
  page.on("pageerror", (e) => errors.push(e.message));
  page.on("response", (response) => {
    if (response.status() >= 400) console.log("HTTP", response.status(), new URL(response.url()).pathname);
  });
  page.on("console", (msg) => {
    if (msg.type() === "error") console.error("browser:", msg.text().slice(0, 240));
  });
  await page.addInitScript(
    ({ account, origin }) => {
      if (self !== top || location.origin !== origin) return;
      localStorage.setItem("apas_token", account.token);
      localStorage.setItem("apas_user_id", account.user_id);
      localStorage.setItem("apas_user_email", account.user_email);
    },
    { account, origin: web.origin },
  );
  await page.goto(location);
  return page;
};
const button = (page, name) => page.getByRole("button", { name, exact: true });
const frame = (page) =>
  page
    .frameLocator('iframe[title="App preview"], iframe[title="Application"]')
    .frameLocator('iframe[title="App content"]');
const visible = (page, label) =>
  page.getByText(label, { exact: true }).first().waitFor({ state: "visible", timeout: 90000 });
const checkWidth = async (page) => {
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - innerWidth);
  assert.ok(overflow <= 1, "Horizontal page overflow: " + overflow);
};
const build = async (page, prompt, version) => {
  await page.getByLabel("Describe a change").fill(prompt);
  await button(page, "Build change").click();
  await visible(page, "Verified v" + version);
  console.log("Verified version", version);
};

try {
  browser = await chromium.launch({ chromiumSandbox: true });
  const desktop = await open(web.origin + "/code/apps", 1440, 900);
  await button(desktop, "Build app").waitFor();
  await checkWidth(desktop);
  await snap(desktop, "library");
  await button(desktop, "Connections").click();
  await visible(desktop, "fixture-builder · local (local)");
  await button(desktop, "Close connections").click();
  await desktop.getByLabel("App name", { exact: true }).fill("Feedback board");
  await desktop.getByLabel("Describe your app").fill("Build a feedback board with voting and filters");
  await button(desktop, "Build app").click();
  await visible(desktop, "Verified v1");
  const appURL = desktop.url();
  const id = new URL(appURL).searchParams.get("app");
  assert.ok(id);
  console.log("Verified version 1");
  await button(frame(desktop), "New request").waitFor();
  await snap(desktop, "desktop");
  const phone = await open(appURL, 390, 844, true);
  await button(frame(phone), "New request").click();
  const item = "Private trial record";
  await frame(phone).getByLabel("Title").fill(item);
  // Wait past a host list poll. In-progress editing must survive refresh.
  await phone.waitForTimeout(8200);
  assert.equal(await frame(phone).getByLabel("Title").inputValue(), item);
  await button(phone, "Checks").click();
  await button(phone, "Preview").click();
  assert.equal(await frame(phone).getByLabel("Title").inputValue(), item);
  await button(frame(phone), "Add request").click();
  await visible(phone, "Saved");
  await button(phone, "Code").click();
  await button(phone, "Preview").click();
  await visible(frame(phone), item);
  await phone.reload();
  await visible(frame(phone), item);
  await snap(phone, "phone");
  await checkWidth(phone);
  await button(phone, "Build").click();
  await phone.getByLabel("Describe a change").waitFor();
  await snap(phone, "phone-build");
  await checkWidth(phone);
  // Simulate the smaller visual viewport that iOS reports above its keyboard.
  await phone.getByLabel("Describe a change").fill("Keyboard test");
  await phone.evaluate(() => {
    Object.defineProperty(visualViewport, "height", { value: 380 });
    Object.defineProperty(visualViewport, "offsetTop", { value: 20 });
    visualViewport.dispatchEvent(new Event("resize"));
  });
  const send = await button(phone, "Build change").boundingBox();
  assert.ok(send && send.y >= 20 && send.y + send.height <= 400, "Build button behind the keyboard");
  assert.equal(await phone.getByLabel("Describe a change").inputValue(), "Keyboard test");
  await phone.close();

  await build(desktop, "Add search", 2);
  await build(desktop, "Show total votes", 3);
  assert.ok(stack.calls.some((input) => input.correction?.reason.includes("New request")));
  await build(desktop, "Hide completed items", 4);
  assert.doesNotMatch(JSON.stringify(stack.calls), /Private trial record/);
  await visible(frame(desktop), item);
  await snap(desktop, "final-board");
  await button(frame(desktop), "Hide completed").click();
  await visible(frame(desktop), "Show all");
  await button(desktop, "Checks").click();
  await visible(desktop, "Version 4 checks");
  await snap(desktop, "checks");
  await button(desktop, "Code").click();
  await desktop.getByLabel("Source file").selectOption("styles.css");
  await button(desktop, "Release").click();
  const downloads = desktop.waitForEvent("download");
  await button(desktop, "Download ZIP").click();
  const archive = readFileSync(await (await downloads).path());
  const zip = unzipSync(archive);
  assert.doesNotMatch(Buffer.from(zip["seed.json"]).toString(), /Private trial record/);
  if (snaps) writeFileSync(join(snaps, "feedback-board.zip"), archive);
  const portable = join(stack.root, "export");
  mkdirSync(portable);
  for (const [name, data] of Object.entries(zip)) {
    assert.match(name, /^[\w.-]+$/);
    writeFileSync(join(portable, name), data);
  }
  const exported = spawn(process.execPath, ["server.mjs"], { cwd: portable, env: { PATH: process.env.PATH } });
  try {
    const [line] = await once(createInterface({ input: exported.stdout }), "line");
    const page = await browser.newPage();
    await page.goto(line.split(" ").at(-1));
    await button(frame(page), "Hide completed").waitFor();
    await page.close();
  } finally {
    exported.kill();
  }
  await button(desktop, "Deploy locally").click();
  await button(desktop, "Start version 4 on Studio laptop").click();
  await button(desktop, "Stop deployment").waitFor();
  const deployment = (await request({ action: "get", id })).deployment;
  assert.equal(deployment.url, undefined);
  await stack.edit(["connect", "github", "--repo", "test/board"], randomBytes(32).toString("hex"));
  await button(desktop, "Connections").click();
  await button(desktop, "Refresh").click();
  await visible(desktop.getByRole("dialog"), "test/board");
  await button(desktop, "Close connections").click();
  const released = await browser.newPage();
  await button(desktop, "Show private link").click();
  const url = await desktop.getByLabel("Private deployment link").inputValue();
  await stack.edit(["disconnect", "github"]);
  await button(desktop, "Connections").click();
  await button(desktop, "Refresh").click();
  await visible(desktop.getByRole("dialog"), "No repositories configured.");
  await button(desktop, "Close connections").click();
  assert.deepEqual((await request({ action: "get", id })).deployment, deployment);
  assert.equal(await desktop.getByLabel("Private deployment link").inputValue(), url);
  await button(desktop, "Hide link").click();
  await released.goto(url);
  await button(frame(released), "Hide completed").waitFor();
  assert.equal(await frame(released).getByText(item).count(), 0);
  await released.close();
  await button(desktop, "Stop deployment").click();
  await button(desktop, "Confirm stop").click();
  await button(desktop, "Deploy locally").waitFor();
  await button(desktop, "Versions").click();
  await button(desktop, "Restore").last().click();
  await button(desktop, "Restore version 1").click();
  await visible(frame(desktop), item);
  assert.equal(await frame(desktop).getByLabel("Search requests").count(), 0);
  await eventually(async () => (await request({ action: "get", id })).current === 1);
  const count = stack.calls.length;
  await desktop.getByLabel("Describe a change").fill("Wait for stop");
  await button(desktop, "Build change").click();
  await button(desktop, "Stop").click();
  await visible(desktop, "Stopped");
  assert.equal(stack.calls.length, count + 1);
  await stack.restart();
  await desktop.reload();
  await visible(frame(desktop), item);
  for (const [w, h, touch, dark] of [
    [320, 680, true, false],
    [768, 1024, true, true],
    [1024, 768, false, true],
  ]) {
    const page = await open(appURL, w, h, touch, dark);
    await visible(frame(page), item);
    await checkWidth(page);
    const fits = await page.locator(".a-tab:visible span:first-of-type").evaluateAll((spans) =>
      spans.every((span) => {
        const height = parseFloat(getComputedStyle(span).lineHeight);
        return span.offsetHeight <= height + 1 && span.offsetWidth <= span.parentElement.clientWidth + 1;
      }),
    );
    assert.ok(fits, "Tool label wrapping or clipping at " + w);
    if (w === 1024) {
      await page.evaluate(() => document.documentElement.classList.add("touch-layout"));
      await button(page, "Build").click();
      await page.getByLabel("Describe a change").waitFor();
      await button(page, "Preview").click();
      await visible(frame(page), item);
    }
    await snap(page, "app-" + w);
    for (const tab of ["Checks", "Code", "Versions", "Release", ...(touch ? ["Build"] : [])]) {
      await button(page, tab).click();
      await checkWidth(page);
    }
    await page.close();
  }
  const beforeEdit = stack.calls.length;
  await button(desktop, "Code").click();
  const editor = desktop.getByLabel("Edit App.tsx");
  const working = await editor.inputValue();
  await editor.fill(working.replace("New request", "Wrong label"));
  await button(desktop, "Check and save").click();
  await visible(desktop, "Build failed");
  assert.equal((await request({ action: "get", id })).current, 1);
  assert.match(await editor.inputValue(), /Wrong label/);
  await editor.fill(working.replace("Feedback board", "Customer ideas"));
  await button(desktop, "Preview").click();
  await visible(frame(desktop), "Feedback board");
  await button(desktop, "Code").click();
  assert.match(await editor.inputValue(), /Customer ideas/);
  await snap(desktop, "editor");
  await button(desktop, "Check and save").click();
  await visible(desktop, "Verified v5");
  await visible(frame(desktop), "Customer ideas");
  await visible(frame(desktop), item);
  assert.equal(stack.calls.length, beforeEdit);
  await desktop.close();
  await stack.edit(["disconnect", "local"]);
  const example = await open(web.origin + "/code/apps", 390, 844, true);
  await button(example, "Use example").waitFor();
  await button(example, "Connect a model").waitFor();
  assert.ok(await button(example, "Build app").isDisabled());
  await snap(example, "no-account");
  await button(example, "Use example").click();
  await button(frame(example), "New request").waitFor();
  await checkWidth(example);
  assert.equal(stack.calls.length, beforeEdit);
  assert.deepEqual(errors, []);
  console.log(
    "Browser passed. Three follow-ups, prior flow repair, save, restore, stop, restart, export, local deployment and direct editing.",
  );
} catch (error) {
  for (const [i, page] of pages.entries())
    if (!page.isClosed()) {
      await snap(page, "failed-" + i).catch(() => {});
      console.log("Visible result:", (await page.locator("body").innerText()).slice(0, 900));
    }
  if (errors.length) console.error(errors.slice(0, 6));
  throw error;
} finally {
  await browser?.close();
  await stack.close();
}
