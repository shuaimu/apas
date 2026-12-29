import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import {
  validateClientMessage,
  validateCodeEvent,
  validateServerMessage,
  validateJobContract,
  validateWorkerContract,
} from "../src/validators.js";

const fixturesDirectory = fileURLToPath(new URL("../fixtures", import.meta.url));

describe("Rust protocol golden fixtures", () => {
  for (const name of readdirSync(fixturesDirectory).filter((value) => value.endsWith(".json"))) {
    it(`accepts ${name}`, () => {
      const value: unknown = JSON.parse(readFileSync(`${fixturesDirectory}/${name}`, "utf8"));
      const result = name.startsWith("web-")
        ? validateClientMessage(value)
        : name.startsWith("server-")
          ? validateServerMessage(value)
          : name === "job-receipt.json"
            ? validateJobContract("receipt", value)
            : name === "job-events.json"
              ? validateJobContract("events", value)
              : name === "job-error.json"
                ? validateJobContract("error", value)
                : name === "code-event.json"
                  ? validateCodeEvent(value)
                  : (() => { throw new Error(`Unclassified protocol fixture: ${name}`); })();
      expect(result.errors).toEqual([]);
      expect(result.valid).toBe(true);
    });
  }

  it("keeps an older client connected: its schema accepts a pane summary with the autopilot block", async () => {
    const { default: Ajv2020 } = await import("ajv/dist/2020.js");
    const legacySchema = JSON.parse(readFileSync(
      fileURLToPath(new URL("./legacy/server-to-web.pre-autopilot.schema.json", import.meta.url)), "utf8"));
    const validate = new Ajv2020({ allErrors: true, strict: false }).compile(legacySchema);
    const sessions = JSON.parse(readFileSync(`${fixturesDirectory}/server-sessions-autopilot.json`, "utf8"));
    expect(sessions.sessions[0].panes[0].autopilot.support).toBe("supported");
    expect(validate(sessions)).toBe(true);
    // The new frames are what that schema cannot read, which is why the
    // server sends them only to viewers that negotiated tab_autopilot_v1.
    const state = JSON.parse(readFileSync(`${fixturesDirectory}/server-pane-autopilot-state.json`, "utf8"));
    expect(validate(state)).toBe(false);
    const receipt = JSON.parse(readFileSync(`${fixturesDirectory}/server-pane-autopilot-receipt.json`, "utf8"));
    expect(validate(receipt)).toBe(false);
  });

  it("keeps older viewers connected: their schema accepts a machine that reports its providers", async () => {
    const { default: Ajv2020 } = await import("ajv/dist/2020.js");
    const legacySchema = JSON.parse(readFileSync(
      fileURLToPath(new URL("./legacy/server-to-web.pre-autopilot.schema.json", import.meta.url)), "utf8"));
    const validate = new Ajv2020({ allErrors: true, strict: false }).compile(legacySchema);
    const machines = JSON.parse(readFileSync(`${fixturesDirectory}/server-machines-providers.json`, "utf8"));
    expect(machines.machines[0].machine.providers[1]).toEqual({ provider: "omp", installed: false, can_install: true });
    // MachineInfo has never closed its properties, so the field needs no
    // viewer capability.
    expect(validate(machines)).toBe(true);
  });

  it("refuses a provider status that leaves out what it answers", () => {
    const machines = JSON.parse(readFileSync(`${fixturesDirectory}/server-machines-providers.json`, "utf8"));
    const withStatus = (status: object) => ({
      ...machines,
      machines: [{ ...machines.machines[0], machine: { ...machines.machines[0].machine, providers: [status] } }],
    });
    expect(validateServerMessage(withStatus({ provider: "omp", installed: true, version: "18.20.2", can_install: true })).valid).toBe(true);
    expect(validateServerMessage(withStatus({ provider: "omp", can_install: true })).valid).toBe(false);
    expect(validateServerMessage(withStatus({ provider: "omp", installed: true })).valid).toBe(false);
    expect(validateServerMessage(withStatus({ provider: "invented", installed: true, can_install: false })).valid).toBe(false);
    const { providers: _providers, ...unknown } = machines.machines[0].machine;
    expect(validateServerMessage({ ...machines, machines: [{ ...machines.machines[0], machine: unknown }] }).valid).toBe(true);
  });

  it("parses an autopilot start that says nothing, and refuses an invented outcome", () => {
    const start = JSON.parse(readFileSync(`${fixturesDirectory}/web-control-pane-autopilot-start.json`, "utf8"));
    expect(validateClientMessage({ ...start, action: { kind: "start", spec: {} } }).valid).toBe(true);
    expect(validateClientMessage({ ...start, action: { kind: "restart" } }).valid).toBe(false);
    const receipt = JSON.parse(readFileSync(`${fixturesDirectory}/server-pane-autopilot-receipt.json`, "utf8"));
    expect(validateServerMessage({ ...receipt, outcome: "probably" }).valid).toBe(false);
  });

  it("keeps older viewers connected: a schema without saved prompts cannot read their frames", async () => {
    const { default: Ajv2020 } = await import("ajv/dist/2020.js");
    const legacySchema = JSON.parse(readFileSync(
      fileURLToPath(new URL("./legacy/server-to-web.pre-autopilot.schema.json", import.meta.url)), "utf8"));
    const validate = new Ajv2020({ allErrors: true, strict: false }).compile(legacySchema);
    // Which is why the server sends them only to viewers that negotiated
    // project_autopilot_prompts_v1.
    for (const name of [
      "server-project-autopilot-prompts.json",
      "server-project-autopilot-prompts-unreadable.json",
      "server-autopilot-prompts-receipt.json",
    ]) {
      const frame = JSON.parse(readFileSync(`${fixturesDirectory}/${name}`, "utf8"));
      expect(validate(frame), name).toBe(false);
    }
  });

  it("keeps an older native build connected: its schema accepts every frame it can be sent, with the open-state fields", async () => {
    const { default: Ajv2020 } = await import("ajv/dist/2020.js");
    const legacySchema = JSON.parse(readFileSync(
      fileURLToPath(new URL("./legacy/server-to-web.pre-open-state.schema.json", import.meta.url)), "utf8"));
    const validate = new Ajv2020({ allErrors: true, strict: false }).compile(legacySchema);
    const read = (name: string) => JSON.parse(readFileSync(`${fixturesDirectory}/${name}`, "utf8"));

    // The fields ride on entries that schema has never closed, so they need
    // no viewer capability and the server strips nothing for older viewers.
    for (const name of ["SessionInfo", "MachineProjectInfo", "MachineWithProjects"]) {
      expect(legacySchema.$defs[name], name).toBeDefined();
      expect(legacySchema.$defs[name].additionalProperties, name).toBeUndefined();
      expect(legacySchema.$defs[name].unevaluatedProperties, name).toBeUndefined();
    }
    for (const field of ["open_state", "part", "part_reason", "other_hosts"]) {
      expect(legacySchema.$defs.MachineProjectInfo.properties[field], field).toBeUndefined();
    }
    expect(legacySchema.$defs.SessionInfo.properties.open_state).toBeUndefined();

    const sessions = read("server-sessions-open-state.json");
    expect(sessions.sessions.map((session: { open_state?: string }) => session.open_state))
      .toEqual(["open", "closed", undefined]);
    expect(validate(sessions), JSON.stringify(validate.errors)).toBe(true);

    const machines = read("server-machines-open-state.json");
    const [open, closed, notRecorded, registeredOnly] = machines.machines[0].projects;
    expect([open.open_state, open.part, open.other_hosts.length]).toEqual(["open", "not_started", 2]);
    expect(open.part_reason).toBe(open.last_error);
    expect([closed.open_state, closed.part]).toEqual(["closed", undefined]);
    expect([notRecorded.open_state, notRecorded.part]).toEqual([undefined, "running"]);
    expect(Object.keys(registeredOnly).some((key) => ["open_state", "part", "part_reason", "other_hosts"].includes(key))).toBe(false);
    expect(validate(machines), JSON.stringify(validate.errors)).toBe(true);
    // A machine entry also travels in a registration result.
    const registration = {
      type: "local_project_registered", request_id: "register-1", machine_id: machines.machines[0].machine.machine_id,
      result: { status: "registered", project: open },
    };
    expect(validateServerMessage(registration).errors).toEqual([]);
    expect(validate(registration), JSON.stringify(validate.errors)).toBe(true);

    // The frames that schema cannot read are the ones added since, which is
    // why the server sends them only to viewers that negotiated
    // project_open_state_v1 or codex_instances_v1. Every other frame in the
    // fixtures is one an older viewer can be sent.
    const gated = ["project_open_state", "codex_instances", "codex_instance_receipt"];
    const newFrames: string[] = [];
    for (const name of readdirSync(fixturesDirectory).filter((value) => value.startsWith("server-") && value.endsWith(".json"))) {
      const frame = read(name);
      if (gated.includes(frame.type)) {
        newFrames.push(name);
        expect(validate(frame), name).toBe(false);
      } else {
        expect(validate(frame), `${name}: ${JSON.stringify(validate.errors)}`).toBe(true);
      }
    }
    expect(newFrames.sort()).toEqual([
      "server-codex-instance-receipt.json",
      "server-codex-instances-inaccessible.json",
      "server-codex-instances.json",
      "server-project-open-state-closed.json",
      "server-project-open-state-not-recorded.json",
      "server-project-open-state-refused.json",
      "server-project-open-state.json",
    ]);

    // A build older still, from before autopilot, reads the entries too.
    const older = new Ajv2020({ allErrors: true, strict: false }).compile(JSON.parse(readFileSync(
      fileURLToPath(new URL("./legacy/server-to-web.pre-autopilot.schema.json", import.meta.url)), "utf8")));
    expect(older(sessions), JSON.stringify(older.errors)).toBe(true);
    expect(older(machines), JSON.stringify(older.errors)).toBe(true);
    expect(older(read("server-project-open-state.json"))).toBe(false);
  });

  it("reads a not-recorded project as a frame without a state, and refuses an invented state or part", () => {
    const read = (name: string) => JSON.parse(readFileSync(`${fixturesDirectory}/${name}`, "utf8"));
    const open = read("server-project-open-state.json");
    expect(open.state).toBe("open");
    expect(open.machines.map((machine: { part: string }) => machine.part)).toEqual(["running", "waiting_offline"]);
    const notRecorded = read("server-project-open-state-not-recorded.json");
    expect("state" in notRecorded || "set_by" in notRecorded || "set_kind" in notRecorded || "set_at" in notRecorded).toBe(false);
    expect(notRecorded.machines[1].machine_id).toBeUndefined();
    expect(validateServerMessage(notRecorded).errors).toEqual([]);

    expect(validateServerMessage({ ...open, state: "not_recorded" }).valid).toBe(false);
    expect(validateServerMessage({ ...open, set_kind: "automatic" }).valid).toBe(false);
    const withPart = (part: string) => ({ ...open, machines: [{ ...open.machines[0], part }] });
    for (const part of ["running", "starting", "waiting_offline", "not_started", "still_running"]) {
      expect(validateServerMessage(withPart(part)).errors, part).toEqual([]);
    }
    expect(validateServerMessage(withPart("paused")).valid).toBe(false);
    const { machines: _machines, ...withoutMachines } = open;
    expect(validateServerMessage(withoutMachines).valid).toBe(false);
    const { owns_tabs: _ownsTabs, ...withoutOwnership } = open.machines[0];
    expect(validateServerMessage({ ...open, machines: [withoutOwnership] }).valid).toBe(false);

    // The entry fields share those vocabularies.
    const machines = read("server-machines-open-state.json");
    const withProject = (project: object) => ({
      ...machines, machines: [{ ...machines.machines[0], projects: [{ ...machines.machines[0].projects[0], ...project }] }],
    });
    expect(validateServerMessage(withProject({})).errors).toEqual([]);
    expect(validateServerMessage(withProject({ open_state: "ajar" })).valid).toBe(false);
    expect(validateServerMessage(withProject({ part: "paused" })).valid).toBe(false);
    expect(validateServerMessage(withProject({ other_hosts: [{ hostname: "zoo-005" }] })).valid).toBe(false);
    const sessions = read("server-sessions-open-state.json");
    expect(validateServerMessage({ ...sessions, sessions: [{ ...sessions.sessions[0], open_state: "ajar" }] }).valid).toBe(false);
  });

  it("keeps an older viewer connected: its schema accepts a tab on a named Codex instance", async () => {
    const { default: Ajv2020 } = await import("ajv/dist/2020.js");
    const legacySchema = JSON.parse(readFileSync(
      fileURLToPath(new URL("./legacy/server-to-web.pre-open-state.schema.json", import.meta.url)), "utf8"));
    const validate = new Ajv2020({ allErrors: true, strict: false }).compile(legacySchema);
    expect(legacySchema.$defs.PaneConfig.properties.codex_instance).toBeUndefined();
    const roster = JSON.parse(readFileSync(`${fixturesDirectory}/server-pane-list-instances.json`, "utf8"));
    const named = { ...roster, panes: roster.panes.map((pane: object) => ({ ...pane, codex_instance: "0a1b2c3d4e5f" })) };
    // The roster goes to every viewer, so the id needs no viewer capability.
    expect(validate(named), JSON.stringify(validate.errors)).toBe(true);
    expect(validateServerMessage(named).errors).toEqual([]);
    expect(validateServerMessage({ ...named, panes: [{ ...named.panes[0], codex_instance: 7 }] }).valid).toBe(false);
  });

  it("keeps older viewers connected: their schemas accept a pane summary that names its Codex instance", async () => {
    const { default: Ajv2020 } = await import("ajv/dist/2020.js");
    const sessions = JSON.parse(readFileSync(`${fixturesDirectory}/server-sessions-codex-instance.json`, "utf8"));
    const [, named] = sessions.sessions[0].panes;
    expect(named.codex_instance).toBe("0a1b2c3d4e5f");
    // Session lists go to every viewer, so the id needs no viewer capability.
    for (const name of ["pre-autopilot", "pre-open-state"]) {
      const legacySchema = JSON.parse(readFileSync(
        fileURLToPath(new URL(`./legacy/server-to-web.${name}.schema.json`, import.meta.url)), "utf8"));
      const summary = legacySchema.$defs.MobilePaneSummary;
      expect(summary.properties.codex_instance, name).toBeUndefined();
      expect(summary.additionalProperties, name).toBeUndefined();
      expect(summary.unevaluatedProperties, name).toBeUndefined();
      const validate = new Ajv2020({ allErrors: true, strict: false }).compile(legacySchema);
      expect(validate(sessions), `${name}: ${JSON.stringify(validate.errors)}`).toBe(true);
    }
    const withPane = (pane: object) => validateServerMessage({
      ...sessions, sessions: [{ ...sessions.sessions[0], panes: [pane] }],
    });
    expect(withPane({ ...named, codex_instance: 7 }).valid).toBe(false);
    const { codex_instance: _codexInstance, ...onDefault } = named;
    expect(withPane(onDefault).errors).toEqual([]);
  });

  it("parses each Codex instance change and refuses an invented one", () => {
    const signIn = JSON.parse(readFileSync(`${fixturesDirectory}/web-change-codex-instance-sign-in.json`, "utf8"));
    const instance_id = signIn.action.instance_id;
    const withAction = (action: object) => validateClientMessage({ ...signIn, action });
    for (const action of [
      { type: "add", name: "Team login" },
      { type: "rename", instance_id, name: "Spare" },
      { type: "delete", instance_id },
      { type: "sign_in", instance_id, notice: 1 },
      { type: "cancel_sign_in", instance_id },
      { type: "sign_out", instance_id },
    ]) {
      expect(withAction(action).errors, action.type).toEqual([]);
    }
    // A sign-in says which notice the person was shown.
    expect(withAction({ type: "sign_in", instance_id }).valid).toBe(false);
    expect(withAction({ type: "sign_in_with_token", instance_id }).valid).toBe(false);
    expect(withAction({ type: "sign_out" }).valid).toBe(false);
    const { session_id: _sessionId, ...withoutSession } = signIn;
    expect(validateClientMessage(withoutSession).errors).toEqual([]);
    const { machine_id: _machineId, ...withoutMachine } = signIn;
    expect(validateClientMessage(withoutMachine).valid).toBe(false);
  });

  it("reads a machine's Codex instances with the code on the viewer's own sign-in only", () => {
    const frame = JSON.parse(readFileSync(`${fixturesDirectory}/server-codex-instances.json`, "utf8"));
    const [theirs, signedOut, mine] = frame.view.instances;
    expect([theirs.state, theirs.signed_in_by_me, theirs.signing_in]).toEqual(["signed_in", false, undefined]);
    expect([signedOut.state, signedOut.can_sign_in, signedOut.signing_in]).toEqual(["signed_out", true, undefined]);
    expect(mine.signing_in.mine).toBe(true);
    expect(mine.signing_in.code.verification_url.startsWith("https://auth.openai.com/")).toBe(true);

    const withInstance = (instance: object) => validateServerMessage({ ...frame, view: { ...frame.view, instances: [instance] } });
    // Someone else's sign-in under way, and one Codex has not answered yet.
    expect(withInstance({ ...signedOut, signing_in: { mine: false } }).errors).toEqual([]);
    // A flag that is missing is not a permission that is refused.
    const { can_sign_out: _canSignOut, ...withoutFlag } = theirs;
    expect(withInstance(withoutFlag).valid).toBe(false);
  });

  it("parses each saved-prompt change and refuses an invented one", () => {
    const save = JSON.parse(readFileSync(`${fixturesDirectory}/web-update-autopilot-prompts-save.json`, "utf8"));
    const { replace: _replace, ...withoutReplace } = save.change;
    expect(validateClientMessage({ ...save, change: withoutReplace }).valid).toBe(true);
    expect(validateClientMessage({ ...save, change: { kind: "set_default" } }).valid).toBe(true);
    expect(validateClientMessage({ ...save, change: { kind: "rename", name: "x" } }).valid).toBe(false);
    expect(validateClientMessage({ ...save, change: { kind: "delete" } }).valid).toBe(false);
    const list = JSON.parse(readFileSync(`${fixturesDirectory}/server-project-autopilot-prompts.json`, "utf8"));
    const { updated_at: _updatedAt, ...undated } = list.prompts[0];
    expect(validateServerMessage({ ...list, prompts: [undated] }).valid).toBe(false);
  });

  it("still parses the retired Pi provider, in a frame from an older client and in a stored roster", () => {
    // Pi can no longer be created, and the server refuses a request for it.
    // The value stays in the schema so the frame is refused with a sentence
    // instead of dropping the socket, and so an old roster still loads.
    const add = JSON.parse(readFileSync(`${fixturesDirectory}/web-add-pane-targeted.json`, "utf8"));
    expect(validateClientMessage({ ...add, provider: "pi" }).valid).toBe(true);
    expect(validateClientMessage({ ...add, provider: "omp" }).valid).toBe(true);
    expect(validateClientMessage({ ...add, provider: "invented" }).valid).toBe(false);

    const roster = JSON.parse(readFileSync(`${fixturesDirectory}/server-pane-list-instances.json`, "utf8"));
    expect(roster.panes.length).toBeGreaterThan(0);
    const withPi = { ...roster, panes: roster.panes.map((pane: object) => ({ ...pane, provider: "pi" })) };
    expect(validateServerMessage(withPi).errors).toEqual([]);
  });

  it("rejects an unknown client mutation", () => {
    expect(validateClientMessage({ type: "invented_mutation" }).valid).toBe(false);
  });

  it("accepts an input refusal acknowledgement but not an invented mutation kind", () => {
    const refusal = JSON.parse(readFileSync(`${fixturesDirectory}/server-mutation-ack-input.json`, "utf8"));
    expect(validateServerMessage({ ...refusal, mutation: "approval" }).valid).toBe(true);
    expect(validateServerMessage({ ...refusal, mutation: "invented" }).valid).toBe(false);
  });

  it("rejects a job mutation with an unsafe sequence number", () => {
    expect(validateJobContract("mutation_request", {
      request_id: "7c6d2400-7b4b-455d-b732-7f066dab7a24",
      expected_version: Number.MAX_SAFE_INTEGER + 1,
    }).valid).toBe(false);
  });

  it("rejects unsafe worker versions and accidental mutation fields", () => {
    const request = {
      request_id: "7c6d2400-7b4b-455d-b732-7f066dab7a24",
      expected_version: 12,
    };
    expect(validateWorkerContract("mutation_request", request).valid).toBe(true);
    expect(validateWorkerContract("mutation_request", {
      ...request, expected_version: Number.MAX_SAFE_INTEGER + 1,
    }).valid).toBe(false);
    expect(validateWorkerContract("mutation_request", {
      ...request, approve_recurring: true,
    }).valid).toBe(false);
  });

  it("requires an execution reservation and refuses model delivery assertions", () => {
    const result = {
      version: 1,
      worker_id: "7c6d2400-7b4b-455d-b732-7f066dab7a24",
      reservation_id: "7c6d2400-7b4b-455d-b732-7f066dab7a25",
      mandate_revision: 1, backlog_revision: 0, schedule_generation: 1,
      purpose: "inspection", disposition: "no_work", summary: "No eligible maintenance work.",
      checklist: [], upserts: [], selected_item_id: null,
    };
    expect(validateWorkerContract("execution_result", result).valid).toBe(true);
    const { reservation_id: _reservation, ...unbound } = result;
    expect(validateWorkerContract("execution_result", unbound).valid).toBe(false);
    expect(validateWorkerContract("execution_result", {
      ...result, pull_request_merged: true,
    }).valid).toBe(false);
    expect(validateWorkerContract("execution_result", {
      ...result, disposition: "published",
    }).valid).toBe(false);
  });

  it("enforces signed priority boundaries on backlog edits", () => {
    const request = {
      request_id: "7c6d2400-7b4b-455d-b732-7f066dab7a24",
      expected_version: 1,
      item_id: "7c6d2400-7b4b-455d-b732-7f066dab7a25",
      expected_item_revision: null,
      item: {
        title: "Fix the documented boundary", instruction: "Correct the checked range.",
        acceptance_criteria: ["Boundary inputs produce the documented result."],
        scope_rationale: "Within the approved correctness mandate.",
        evidence: [], priority: 0, dependencies: [],
      },
    };
    for (const priority of [-2_147_483_648, 2_147_483_647]) {
      expect(validateWorkerContract("item_request", {
        ...request, item: { ...request.item, priority },
      }).valid).toBe(true);
    }
    for (const priority of [-2_147_483_649, 2_147_483_648, 1.5]) {
      expect(validateWorkerContract("item_request", {
        ...request, item: { ...request.item, priority },
      }).valid).toBe(false);
    }
  });

  it("rejects an unknown job receipt state instead of implying acceptance", () => {
    expect(validateJobContract("receipt", {
      request_id: "7c6d2400-7b4b-455d-b732-7f066dab7a24",
      operation: "cancel",
      status: "probably_stopped",
      job_id: null,
      run_id: null,
      error_code: null,
      message: null,
    }).valid).toBe(false);
  });

  it("requires full descriptions only for the flat project list contract", () => {
    const id = "7c6d2400-7b4b-455d-b732-7f066dab7a24";
    const summary = {
      id, project_id: "project-a", project_name: "Project A", title: "Short title",
      state: "running", state_version: 4, current_run_id: id, cluster_owner_user_id: id,
      machine_id: id, hostname: "host", created_at: "2026-11-09T00:00:00Z",
      updated_at: "2026-11-09T00:00:00Z", attention_count: 0,
      usage: { elapsed_seconds: 1, input_tokens: 1, output_tokens: 1, spend_micro_usd: 1, estimated: false },
      limits: { elapsed_seconds: 120, spend_micro_usd: 1000, attempts: 1, cpu_millis: 1000,
        memory_bytes: 536_870_912, workspace_bytes: 67_108_864, output_bytes: 4096,
        pids: 16, model_concurrency: 2, model_output_tokens: 1024 },
      allowed_actions: { admit: false, answer: false, cancel: true, retry: false,
        retry_publication: false, manage_policy: false },
    };
    const legacy = { jobs: [summary], next_cursor: null };
    expect(validateJobContract("list", legacy).valid).toBe(true);
    expect(validateJobContract("project_list", legacy).valid).toBe(false);
    const description = `${"完整任务说明。".repeat(30)}\nPreserve the approved instruction.`;
    expect(validateJobContract("project_list", {
      jobs: [{ ...summary, description }], next_cursor: "older",
    }).errors).toEqual([]);
    expect(validateJobContract("project_list", {
      jobs: [{ ...summary, description: null }], next_cursor: null,
    }).valid).toBe(false);
  });
});
