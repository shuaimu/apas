import { chromium } from "playwright";
import { attach } from "./preview.mjs";
import { check, documentJSON, Problem, text } from "./store.mjs";

const sizes = [
  { label: "Desktop", width: 1280, height: 800 },
  { label: "Phone", width: 375, height: 812 },
];

// These are instructions to the verifier. Never accept JS, paths, selectors,
// URLs or playbooks to execute from a model.
export function flows(value) {
  check(Array.isArray(value) && value.length > 0 && value.length <= 8, "Supply one to eight interaction checks.");
  return value.map((flow) => {
    const name = text(flow?.name, 100, "Check name");
    check(
      Array.isArray(flow.steps) && flow.steps.length >= 2 && flow.steps.length <= 12,
      "Each check needs 2 to 12 steps.",
    );
    const steps = flow.steps.map((step) => {
      const type = step?.type;
      if (type === "reload") return { type };
      check(["fill", "click", "select", "see", "missing"].includes(type), "Unsupported browser check step.");
      const label = text(step.label, 150, "Accessible button, field or expected text");
      if (type === "fill" || type === "select")
        return { type, label, value: text(step.value, 300, "Input value") };
      return { type, label };
    });
    check(
      steps.some((s) => s.type === "click" || s.type === "fill" || s.type === "select") &&
        steps.some((s) => s.type === "see") &&
        ["see", "missing"].includes(steps.at(-1).type),
      "Exercise a control, include a visible result and end each check with an assertion.",
    );
    return { name, steps };
  });
}

async function stepIn(frame, step) {
  const exact = { exact: true };
  switch (step.type) {
    case "fill":
      return frame.getByLabel(step.label, exact).fill(step.value);
    case "select":
      return frame.getByLabel(step.label, exact).selectOption({ label: step.value });
    case "click":
      return frame.getByRole("button", { ...exact, name: step.label }).click();
    case "see":
      return frame.getByText(step.label, exact).first().waitFor({ state: "visible" });
    case "missing":
      return frame.getByText(step.label, exact).first().waitFor({ state: "hidden" });
  }
}

// The verifier drives the same opaque frame and save protocol as the download.
// Only synthetic document data ever enters a check. No APAS session, filesystem
// binding or browser automation capability is passed into either document.
async function screen(browser, size, html, source) {
  const { width, height, label } = size;
  const context = await browser.newContext({
    viewport: { width, height },
    offline: true,
    serviceWorkers: "block",
    acceptDownloads: false,
    permissions: [],
    colorScheme: "light",
  });
  try {
    let failure;
    await context.route("**/*", (route) => {
      failure = "External requests are unavailable.";
      return route.abort();
    });
    await context.routeWebSocket("**/*", (socket) => {
      failure = "WebSocket access is unavailable.";
      return socket.close();
    });
    const page = await context.newPage();
    page.setDefaultTimeout(2300);
    page.on("pageerror", (error) => {
      failure = "Runtime error: " + error.message.slice(0, 300);
    });
    page.on("console", (msg) => {
      if (msg.type() === "error") failure = "Browser error: " + msg.text().slice(0, 300);
    });
    await page.setContent("<style>body{margin:0}iframe{display:block;border:0;width:100%;height:100%}</style>");
    await page.addScriptTag({ content: "window.attach = " + attach.toString() });
    const frame = page.frameLocator("iframe").frameLocator('iframe[title="App content"]');
    const root = frame.locator("#app");
    async function healthy() {
      if (failure) throw new Problem(label + " — " + failure);
      const status = await page.evaluate(() => ({ error: window.problem, data: window.saved }));
      check(!status.error, label + " — " + status.error);
      documentJSON(status.data);
      const info = await root.evaluate((el) => ({
        width: el.ownerDocument.documentElement.scrollWidth,
        text: el.innerText.trim().length,
      }));
      check(info.width <= width + 2, label + " — page overflows horizontally at " + width + "px.");
      check(info.text > 0, label + " — the page has no visible text.");
    }
    async function mount(reset) {
      await page.evaluate(
        ({ html, seed, reset }) => {
          window.closeFrame?.();
          if (reset) window.saved = seed;
          const iframe = document.createElement("iframe");
          window.closeFrame = window.attach(
            iframe,
            html,
            window.saved,
            (data) => {
              window.saved = data;
            },
            (message) => {
              window.problem = message;
            },
          );
          document.body.replaceChildren(iframe);
        },
        { html, seed: source.seed, reset },
      );
      try {
        await root.waitFor({ state: "visible" });
      } catch {
        throw new Problem(label + " — " + (failure || "App did not render. Export a default component."));
      }
      await page.waitForTimeout(75);
      await healthy();
    }
    await mount(true);
    const shot = await page.screenshot({ type: "jpeg", quality: 65, timeout: 4500 });
    const results = [];
    for (const [i, flow] of source.checks.entries()) {
      if (i) await mount(true);
      for (const step of flow.steps) {
        if (step.type === "reload") {
          await page.waitForTimeout(80);
          await mount(false);
        } else {
          try {
            await stepIn(frame, step);
          } catch {
            throw new Problem(
              label +
                " — " +
                flow.name +
                ": " +
                (failure ||
                  "Could not " +
                    step.type +
                    " “" +
                    step.label +
                    "”. Check accessible labels and the rendered result."),
            );
          }
        }
      }
      await page.waitForTimeout(60);
      await healthy();
      results.push(flow.name);
    }
    return { label, width, height, results, image: shot.length <= 220000 ? shot.toString("base64") : null };
  } finally {
    await context.close().catch(() => {});
  }
}

export async function verify(html, source, signal, progress = () => {}) {
  const deadline = AbortSignal.any([signal, AbortSignal.timeout(60000)]);
  deadline.throwIfAborted();
  let browser;
  const stop = () => {
    void browser?.close().catch(() => {});
  };
  deadline.addEventListener("abort", stop, { once: true });
  try {
    try {
      browser = await chromium.launch({
        chromiumSandbox: true,
        headless: true,
        timeout: 15000,
        env: {
          HOME: process.env.HOME,
          PATH: process.env.PATH,
          LANG: "en_US.UTF-8",
          TMPDIR: process.env.TMPDIR || "/tmp",
        },
        args: [
          "--disable-background-networking",
          "--disable-extensions",
          "--disable-sync",
          "--disable-quic",
          "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        ],
      });
    } catch {
      throw new Problem(
        "Could not launch sandboxed Chromium. Run apas apps setup and check the host's browser dependencies.",
      );
    }
    const proof = [];
    for (const size of sizes) {
      deadline.throwIfAborted();
      progress(
        "Checking " +
          size.label.toLowerCase() +
          " layout and " +
          source.checks.length +
          (source.checks.length === 1 ? " interaction flow." : " interaction flows."),
      );
      proof.push(await screen(browser, size, html, source));
    }
    deadline.throwIfAborted();
    return proof;
  } catch (error) {
    signal.throwIfAborted();
    if (deadline.aborted) throw new Problem("Browser checks exceeded 60 seconds.");
    if (error instanceof Problem) throw error;
    throw new Problem("Browser checks could not finish. Check the component for rendering loops or navigation.");
  } finally {
    deadline.removeEventListener("abort", stop);
    await browser?.close().catch(() => {});
  }
}
