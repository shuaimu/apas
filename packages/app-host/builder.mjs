import { check, documentJSON, Problem, Store, text, uuid } from "./store.mjs";
import { generate, MAX_OUTPUT } from "./providers.mjs";
import { compile } from "./compile.mjs";
import { flows, verify } from "./verify.mjs";
import { feedback } from "./feedback.mjs";
import { Delivery } from "./delivery.mjs";

const changeLimit = 5 * 60 * 1000;
const bytes = (value) => Buffer.byteLength(JSON.stringify(value));

// Historic flows run unchanged. A user can explicitly retire a check when
// requesting an incompatible UI change. The model cannot drop checks by omission.
export function sourceFiles(output, previous, retained) {
  let value;
  try {
    value = JSON.parse(output.trim().replace(/^```(?:json)?\s*|\s*```$/gi, ""));
  } catch {
    throw new Problem("Return a complete JSON object with properly escaped strings for all source files.");
  }
  check(value && typeof value === "object", "Expected an app source object.");
  const checks = [...retained];
  if (value.checks?.length) {
    for (const flow of flows(value.checks)) {
      if (!checks.some((c) => JSON.stringify(c.steps) === JSON.stringify(flow.steps))) checks.push(flow);
    }
  }
  check(new Set(checks.map((c) => c.name)).size === checks.length, "Use distinct names for interaction checks.");
  const source = {
    summary: text(value.summary, 500, "Version summary"),
    requirements: text(value.requirements, 6000, "Requirements"),
    tsx: text(value.tsx, 75000, "App.tsx"),
    css: text(value.css, 32000, "styles.css"),
    seed: previous?.seed ?? value.seed,
    checks: flows(checks),
  };
  check(Buffer.byteLength(documentJSON(source.seed)) <= 16000, "Keep the example seed under 16 KiB.");
  check(bytes(source) <= 160000, "Reduce the combined size of source files and checks to 160 KB.");
  return source;
}

function diagnostic(error) {
  if (error instanceof Problem) return error.message.slice(0, 500);
  const issue = error?.errors?.[0];
  if (issue && typeof issue.text === "string") {
    return ("App.tsx line " + (issue.location?.line ?? "?") + " — " + issue.text).slice(0, 500);
  }
  return "Could not compile this candidate.";
}

export class Studio {
  active = new Map();
  deliveries = new Set();

  constructor(
    home,
    readConnections,
    { generateSource = generate, verifySource = verify, publishFetch = fetch } = {},
  ) {
    this.store = new Store(home);
    this.readConnections = readConnections;
    this.generateSource = generateSource;
    this.verifySource = verifySource;
    this.delivery = new Delivery(home, this.store, () => readConnections().github, publishFetch);
  }

  detail(id, page = 0) {
    return { ...this.store.detail(id, page), deployment: this.delivery.current(id) };
  }

  async handle(command) {
    const { action, id, version } = command;
    if (action === "list") {
      const { models, github } = this.readConnections();
      return {
        apps: this.store.list(),
        models: [...models.values()].map(({ id, api, model, revision }) => ({ id, api, model, revision })),
        repositories: github?.repositories ?? [],
        githubRevision: github?.revision,
        outputLimit: MAX_OUTPUT,
      };
    }
    uuid(id);
    switch (action) {
      case "get":
        return this.detail(id, command.page);
      case "create":
      case "edit":
      case "change":
        return this.start(command);
      case "stop": {
        const active = this.active.get(id);
        check(active && active.id === command.runId, "That build is no longer active. Refresh the app.");
        active.controller.abort(new Problem("Stopped by the owner."));
        return { stopping: true };
      }
      case "preview":
        return this.store.preview(id, version);
      case "save":
        return this.store.save(command);
      case "restore": {
        this.store.restore(command);
        return this.detail(id);
      }
      case "export":
      case "publish":
      case "deploy":
      case "deployment_link":
      case "undeploy": {
        const operation = this.delivery.handle(command);
        this.deliveries.add(operation);
        try {
          return await operation;
        } finally {
          this.deliveries.delete(operation);
        }
      }
      default:
        throw new Problem("Unknown app action.");
    }
  }

  start(command) {
    const { id, action } = command;
    const edit = action === "edit";
    const provider = edit ? "editor" : command.provider;
    const example = action === "create" && provider === "example";
    const model = edit || example ? undefined : this.readConnections().models.get(provider);
    check(example || edit || model, "Select a configured model connection on this host.");
    if (model)
      check(
        command.modelRevision === model.revision,
        "The model connection changed. Review your selection and try again.",
      );
    check(!this.active.has(id), "A build is already running for this app.");
    check(this.active.size < 2, "Two apps are building on this host. Wait for a slot.");
    const app = action !== "create" ? this.store.app(id) : null;
    const previous = app?.current ? this.store.version(id, app.current).source : null;
    let localSource;
    if (edit) {
      check(previous && command.version === app.current, "Select the current verified version before editing.");
      const tsx = text(command.tsx, 75000, "App.tsx");
      const css = text(command.css, 32000, "styles.css");
      const changed = [tsx !== previous.tsx && "App.tsx", css !== previous.css && "styles.css"].filter(Boolean);
      check(changed.length, "Change the source before running checks.");
      const summary = "Edited " + changed.join(" and ") + ".";
      command = { ...command, retire: [], attempts: 1, prompt: summary };
      localSource = { ...previous, summary, tsx, css };
    }
    const retire = command.retire ?? [];
    check(
      Array.isArray(retire) && retire.every((name) => previous?.checks.some((flow) => flow.name === name)),
      "The selected checks have changed. Refresh this app.",
    );
    const retained = (previous?.checks ?? []).filter((flow) => !retire.includes(flow.name));
    if (example) command = { ...command, attempts: 1, prompt: feedback.requirements };
    const run = this.store.start(command, provider);
    const controller = new AbortController();
    const signal = AbortSignal.any([controller.signal, AbortSignal.timeout(changeLimit)]);
    // Capture the requested revision before starting any asynchronous work.
    const done = this.build(run, model, previous, retained, signal, localSource)
      .catch((error) => {
        const aborted = signal.aborted;
        const state = aborted ? (signal.reason instanceof Problem ? "stopped" : "interrupted") : "failed";
        const message = aborted
          ? signal.reason instanceof Problem
            ? signal.reason.message
            : signal.reason?.name === "TimeoutError"
              ? "Build reached the five minute limit."
              : "App host disconnected. Check usage before retrying."
          : error instanceof Problem
            ? error.message
            : "Build failed on the host.";
        this.store.finish(run, state, message);
      })
      .finally(() => this.active.delete(id));
    this.active.set(id, { controller, id: run.id, done });
    return this.detail(id);
  }

  async build(run, model, previous, retained, signal, localSource) {
    const app = this.store.app(run.app);
    const progress = (message) => this.store.progress(run, message);
    let correction = null;
    const base = previous ? { ...previous, checks: retained } : null;
    let checks = retained;
    while (run.attempt < run.attempts) {
      signal.throwIfAborted();
      run.attempt++;
      let output;
      if (model) {
        check(
          this.readConnections().models.get(model.id) === model,
          "Model connection changed. No more calls were sent.",
        );
        run.model = model.model;
        run.usage.push({ input: null, output: null });
        progress(
          (correction ? "Repairing with " : "Building with ") +
            model.model +
            " · attempt " +
            run.attempt +
            " of " +
            run.attempts,
        );
        // Service and authentication failures are terminal. Only a returned
        // candidate that failed validation can authorize a repair request.
        const next = await this.generateSource(
          model,
          {
            name: app.name,
            brief: app.brief,
            request: run.prompt,
            previous: base,
            correction,
          },
          signal,
        );
        run.usage[run.usage.length - 1] = next.usage;
        output = next.output;
      } else {
        progress(
          localSource
            ? "Checking your source edits. No model call."
            : "Preparing the included feedback board. No model call.",
        );
        output = JSON.stringify(localSource ?? feedback);
      }
      signal.throwIfAborted();
      let source, html, proof;
      try {
        source = sourceFiles(output, previous, checks);
        progress("Compiling App.tsx and styles.css.");
        html = await compile(source);
        signal.throwIfAborted();
        // Keep exercises from a compiled candidate through repair. Dropping
        // a failing check must never be enough to make a repair pass.
        checks = source.checks;
        proof = await this.verifySource(html, source, signal, progress);
      } catch (error) {
        signal.throwIfAborted();
        const reason = diagnostic(error);
        progress(reason);
        if (run.attempt === run.attempts || reason.startsWith("Could not launch sandboxed Chromium")) {
          throw new Problem("No version saved. Review the failed check and request another change.");
        }
        correction = { reason, candidate: source ?? null };
        continue;
      }
      signal.throwIfAborted();
      this.store.finish(run, "ready", "Browser checks passed. Ready to review.", { source, html, proof });
      return;
    }
  }

  interrupt() {
    this.delivery.interrupt();
    for (const { controller } of this.active.values())
      controller.abort(new DOMException("Host disconnected.", "AbortError"));
  }

  async close() {
    this.interrupt();
    await Promise.allSettled([...this.active.values()].map((job) => job.done).concat([...this.deliveries]));
    await this.delivery.close();
    this.store.close();
  }
}
