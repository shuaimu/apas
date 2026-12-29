import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { validateClientMessage, validateServerMessage } from "@apas/protocol";
import { useStore, type PaneConfig } from "./store";
import {
  CODEX_INSTANCES_CAPABILITY,
  codexMachineView,
  type CodexInstanceRequest,
} from "./codexInstances";
import { NOTHING_SENT_TEXT } from "./projectOpenState";

/**
 * Named Codex instances in the store: each machine's view, held in memory
 * only and dropped when it may no longer be shown, and changes that are sent
 * once and never again. These drive the real socket handler with the
 * protocol's golden frames, and check every frame the store sends against the
 * schema the server parses.
 */

const SID = "20000000-0000-4000-8000-000000000001";
const MACHINE = "50000000-0000-4000-8000-000000000002";
const OTHER_MACHINE = "50000000-0000-4000-8000-000000000003";
const USER = "10000000-0000-4000-8000-000000000001";
const TEAM = "0a1b2c3d4e5f";
const SPARE = "1b2c3d4e5f6a";

/** The ordinary Codex terminal profile, and no new one: a named instance
 *  needs no policy change. */
const POLICIES = {
  [SID]: {
    teamAvailable: false,
    allowedLaunchProfiles: ["terminal:codex:official:default"],
    version: 1,
    projectSuspended: false,
    noncompliantPaneIds: [],
  },
};

type MockWs = {
  send: Mock;
  readyState: number;
  onmessage?: (event: MessageEvent) => void;
  onclose?: (event: CloseEvent) => void;
};

function fixture(name: string): Record<string, unknown> {
  return JSON.parse(readFileSync(resolve(__dirname, "../../../protocol/fixtures", name), "utf8"));
}

const VIEW = fixture("server-codex-instances.json");
const NO_ACCESS = fixture("server-codex-instances-inaccessible.json");

async function openSocket(): Promise<MockWs> {
  localStorage.setItem("apas_token", "test-token");
  useStore.setState({ ws: null });
  useStore.getState().connect();
  await new Promise((done) => setTimeout(done, 10));
  return useStore.getState().ws as unknown as MockWs;
}

function deliver(ws: MockWs, message: Record<string, unknown>) {
  ws.onmessage?.(new MessageEvent("message", { data: JSON.stringify(message) }));
}

function authenticate(ws: MockWs, userId = USER, capabilities = [CODEX_INSTANCES_CAPABILITY]) {
  deliver(ws, { type: "authenticated", user_id: userId, negotiated_capabilities: capabilities });
}

/** A connected page that has the golden view. */
async function connectedWithView(): Promise<MockWs> {
  const ws = await openSocket();
  authenticate(ws);
  deliver(ws, VIEW);
  return ws;
}

function sentFrames(ws: MockWs, type: string): Record<string, unknown>[] {
  return ws.send.mock.calls
    .map(([raw]) => JSON.parse(String(raw)) as Record<string, unknown>)
    .filter((frame) => frame.type === type);
}

const views = () => useStore.getState().codexInstances;
const requests = (): CodexInstanceRequest[] => Object.values(useStore.getState().codexInstanceRequests);
const names = () => codexMachineView(views(), MACHINE)?.instances.map((instance) => instance.name);
const change: ReturnType<typeof useStore.getState>["changeCodexInstance"] = (...args) =>
  useStore.getState().changeCodexInstance(...args);

function receipt(requestId: string, overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return { type: "codex_instance_receipt", machine_id: MACHINE, request_id: requestId, accepted: true, ...overrides };
}

const initialState = useStore.getState();

beforeEach(() => {
  localStorage.clear();
  sessionStorage.clear();
  useStore.setState(initialState, true);
  useStore.setState({ userId: USER, codexInstances: {}, codexInstanceRequests: {}, toasts: [] });
});

afterEach(() => {
  vi.useRealTimers();
  useStore.getState().disconnect();
});

describe("negotiation", () => {
  it("advertises codex_instances_v1", async () => {
    const ws = await openSocket();
    const [frame] = sentFrames(ws, "authenticate");
    expect(frame.capabilities).toContain(CODEX_INSTANCES_CAPABILITY);
    expect(validateClientMessage(frame).valid).toBe(true);
  });

  it("holds nothing from, and sends nothing to, a server that did not negotiate it", async () => {
    const ws = await openSocket();
    authenticate(ws, USER, []);
    deliver(ws, VIEW);
    expect(views()).toEqual({});
    expect(change(MACHINE, SID, { type: "sign_out", instance_id: TEAM })).toMatchObject({ success: false });
    expect(sentFrames(ws, "change_codex_instance")).toEqual([]);
    expect(requests()).toEqual([]);
  });
});

describe("a machine's view", () => {
  it("is replaced whole by each frame, one machine at a time", async () => {
    expect(validateServerMessage(VIEW).valid).toBe(true);
    const ws = await connectedWithView();
    deliver(ws, { ...VIEW, machine_id: OTHER_MACHINE });
    expect(names()).toEqual(["Team login", "Spare", "Mine"]);

    const view = VIEW.view as Record<string, unknown>;
    deliver(ws, { ...VIEW, view: { ...view, owner_email: undefined, instances: [] } });
    expect(names()).toEqual([]);
    expect(codexMachineView(views(), MACHINE)?.ownerEmail).toBeUndefined();
    expect(codexMachineView(views(), OTHER_MACHINE)?.instances).toHaveLength(3);
  });

  it("keeps no view, no access and no instances apart", async () => {
    const ws = await openSocket();
    authenticate(ws);
    expect(views()[MACHINE]).toBeUndefined();
    deliver(ws, NO_ACCESS);
    expect(views()[MACHINE]).toEqual({ accessible: false });
    deliver(ws, { ...VIEW, view: { ...(VIEW.view as object), instances: [] } });
    expect(views()[MACHINE]).toMatchObject({ accessible: true, instances: [] });
  });

  it("is dropped when access ends, with its names and code", async () => {
    const ws = await connectedWithView();
    deliver(ws, NO_ACCESS);
    expect(views()).toEqual({ [MACHINE]: { accessible: false } });
  });

  it("is not changed by a malformed frame", async () => {
    const ws = await connectedWithView();
    const { instances: _instances, ...withoutList } = VIEW.view as Record<string, unknown>;
    deliver(ws, { ...VIEW, view: withoutList });
    expect(names()).toEqual(["Team login", "Spare", "Mine"]);
  });

  it("survives a lost connection, and is asked for afresh by the next one", async () => {
    const ws = await connectedWithView();
    ws.onclose?.(new CloseEvent("close", { code: 1006 }));
    // On a phone the code must stay readable while the page is offline.
    expect(codexMachineView(views(), MACHINE)?.instances[2].signingIn?.code?.userCode).toBe("WXYZ-12345");
    const next = await openSocket();
    authenticate(next);
    // Access may have ended while the page was away, and nothing would say so.
    expect(views()).toEqual({});
    deliver(next, VIEW);
    expect(codexMachineView(views(), MACHINE)?.instances[2].signingIn?.code?.userCode).toBe("WXYZ-12345");
  });

  it("goes with the account: at a sign-out, a refused sign-in and another account's", async () => {
    let ws = await connectedWithView();
    change(MACHINE, null, { type: "add", name: "Another" });
    expect(requests()).toHaveLength(1);
    useStore.getState().logout();
    expect([views(), requests()]).toEqual([{}, []]);

    useStore.setState({ userId: USER });
    ws = await connectedWithView();
    change(MACHINE, null, { type: "add", name: "Another" });
    authenticate(ws, "10000000-0000-4000-8000-000000000009");
    expect([views(), requests()]).toEqual([{}, []]);

    ws = await openSocket();
    authenticate(ws);
    deliver(ws, VIEW);
    useStore.getState().login("token-2", "10000000-0000-4000-8000-000000000008", "other@example.com");
    expect(views()).toEqual({});

    ws = await openSocket();
    authenticate(ws);
    deliver(ws, VIEW);
    deliver(ws, { type: "authentication_failed", reason: "expired" });
    expect(views()).toEqual({});
  });

  it("is not taken from a socket the page has left", async () => {
    const old = await connectedWithView();
    useStore.getState().logout();
    useStore.setState({ negotiatedCapabilities: new Set([CODEX_INSTANCES_CAPABILITY]) });
    deliver(old, VIEW);
    expect(views()).toEqual({});
  });

  it("never reaches browser storage, nor does a name or a code", async () => {
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    const ws = await openSocket();
    authenticate(ws, USER, [CODEX_INSTANCES_CAPABILITY, "project_instances_v1"]);
    deliver(ws, VIEW);
    useStore.setState({ sessionId: SID, isAttached: true, projectPolicies: POLICIES });
    const { requestId } = change(MACHINE, SID, { type: "rename", instance_id: TEAM, name: "Renamed login" });
    deliver(ws, receipt(requestId!));
    const added = useStore.getState().addPane(
      "codex", "interactive", undefined, undefined, undefined, undefined, undefined, undefined, "terminal", MACHINE, TEAM,
    );
    expect(added.success).toBe(true);
    ws.onclose?.(new CloseEvent("close", { code: 1006 }));
    const stored = JSON.stringify([setItem.mock.calls, { ...localStorage }, { ...sessionStorage }]);
    for (const secret of ["WXYZ-12345", "auth.openai.com", "Team login", "Renamed login", "colleague@example"]) {
      expect(stored).not.toContain(secret);
    }
    setItem.mockRestore();
  });

  it("does not quote a frame it cannot read in the console", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => {});
    const log = vi.spyOn(console, "log").mockImplementation(() => {});
    const ws = await connectedWithView();
    ws.onmessage?.(new MessageEvent("message", { data: "{\"user_code\": WXYZ-12345" }));
    expect(error).toHaveBeenCalled();
    const written = [...error.mock.calls, ...log.mock.calls].map((call) => call.map((part) => part instanceof Error ? part.message : JSON.stringify(part)).join(" ")).join("\n");
    expect(written).not.toContain("WXYZ");
    error.mockRestore();
    log.mockRestore();
  });
});

describe("changes", () => {
  it("sends the frames the contract names, with a session when there is one", async () => {
    const ws = await connectedWithView();
    change(MACHINE, SID, { type: "sign_in", instance_id: SPARE, notice: 1 });
    change(MACHINE, null, { type: "add", name: "  Team login " });
    for (const action of [
      { type: "rename", instance_id: TEAM, name: "New" },
      { type: "delete", instance_id: TEAM },
      { type: "cancel_sign_in", instance_id: TEAM },
      { type: "sign_out", instance_id: TEAM },
    ] as const) expect(change(MACHINE, undefined, action).success).toBe(true);

    const frames = sentFrames(ws, "change_codex_instance");
    expect(frames).toHaveLength(6);
    for (const frame of frames) expect(validateClientMessage(frame).valid, JSON.stringify(frame)).toBe(true);
    const golden = (name: string) => ({ ...fixture(name), request_id: expect.any(String) });
    expect(frames[0]).toEqual(golden("web-change-codex-instance-sign-in.json"));
    expect(frames[1]).toEqual(golden("web-change-codex-instance-add.json"));
    expect(new Set(frames.map((frame) => frame.request_id)).size).toBe(6);
  });

  it("does not send a name the machine would refuse", async () => {
    const ws = await connectedWithView();
    expect(change(MACHINE, null, { type: "add", name: "default" }).error).toMatch(/Choose another name/);
    expect(change(MACHINE, null, { type: "rename", instance_id: TEAM, name: " " }).error).toBe("Give the Codex login a name.");
    expect(sentFrames(ws, "change_codex_instance")).toEqual([]);
    expect(requests()).toEqual([]);
  });

  it("says that nothing was sent while the page is offline, and queues nothing", async () => {
    const ws = await connectedWithView();
    ws.readyState = WebSocket.CLOSED;
    expect(change(MACHINE, null, { type: "sign_out", instance_id: TEAM })).toEqual({ success: false, error: NOTHING_SENT_TEXT });
    expect(NOTHING_SENT_TEXT).toBe("Not connected to the server. Nothing was sent.");
    expect(requests()).toEqual([]);
    const next = await openSocket();
    authenticate(next);
    expect(sentFrames(next, "change_codex_instance")).toEqual([]);
  });

  it("settles a request by its own receipt only, once", async () => {
    const ws = await connectedWithView();
    const { requestId } = change(MACHINE, null, { type: "sign_in", instance_id: SPARE, notice: 1 });
    deliver(ws, receipt("someone-elses"));
    deliver(ws, receipt(requestId!, { machine_id: OTHER_MACHINE }));
    deliver(ws, receipt(requestId!, { accepted: "yes" }));
    expect(requests()).toMatchObject([{ status: "pending", instanceId: SPARE }]);

    const golden = { ...fixture("server-codex-instance-receipt.json"), request_id: requestId };
    expect(validateServerMessage(golden).valid).toBe(true);
    deliver(ws, golden);
    expect(requests()).toMatchObject([{ status: "refused", reason: "Reload the page to read the current sign-in notice." }]);
    deliver(ws, receipt(requestId!));
    expect(requests()).toMatchObject([{ status: "refused" }]);

    useStore.getState().dismissCodexInstanceRequest(requestId!);
    expect(requests()).toEqual([]);
  });

  it("takes the new instance's id from an accepted add, and marks the outcome as not reported yet", async () => {
    const ws = await connectedWithView();
    const { requestId } = change(MACHINE, null, { type: "add", name: "New" });
    deliver(ws, receipt(requestId!, { instance_id: "3d4e5f6a7b8c" }));
    const [request] = requests();
    expect(request).toMatchObject({ status: "accepted", instanceId: "3d4e5f6a7b8c" });
    expect(request.revisionAtAnswer).toBe(codexMachineView(views(), MACHINE)?.revision);
    deliver(ws, VIEW);
    expect(codexMachineView(views(), MACHINE)?.revision).toBeGreaterThan(request.revisionAtAnswer!);
  });

  it("reports a missing answer after 25 seconds, resends nothing, and believes a late one", async () => {
    vi.useFakeTimers();
    localStorage.setItem("apas_token", "test-token");
    useStore.setState({ ws: null });
    useStore.getState().connect();
    await vi.advanceTimersByTimeAsync(10);
    const ws = useStore.getState().ws as unknown as MockWs;
    authenticate(ws);
    const { requestId } = change(MACHINE, null, { type: "delete", instance_id: TEAM });
    await vi.advanceTimersByTimeAsync(24_900);
    expect(requests()).toMatchObject([{ status: "pending" }]);
    useStore.getState().dismissCodexInstanceRequest(requestId!);
    expect(requests()).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(200);
    expect(requests()).toMatchObject([{ status: "unconfirmed", cause: "timeout" }]);
    // Short of the page's own reconnect, after which a receipt cannot come.
    await vi.advanceTimersByTimeAsync(5_000);
    expect(useStore.getState().ws).toBe(ws);
    expect(sentFrames(ws, "change_codex_instance")).toHaveLength(1);
    deliver(ws, receipt(requestId!));
    expect(requests()).toMatchObject([{ status: "accepted" }]);
    expect(requests()[0].cause).toBeUndefined();
  });

  it("reports a change as not confirmed when the connection closes, and does not send it again", async () => {
    const ws = await connectedWithView();
    change(MACHINE, null, { type: "sign_out", instance_id: TEAM });
    ws.onclose?.(new CloseEvent("close", { code: 1006 }));
    expect(requests()).toMatchObject([{ status: "unconfirmed", cause: "connection" }]);
    const next = await openSocket();
    authenticate(next);
    deliver(next, VIEW);
    expect(sentFrames(next, "change_codex_instance")).toEqual([]);
    // The person is still told, on the new connection.
    expect(requests()).toMatchObject([{ status: "unconfirmed" }]);
  });
});

describe("a tab on a named instance", () => {
  const addCodex = (codexInstance?: string, provider = "codex") => {
    useStore.setState({ sessionId: SID, isAttached: true, projectPolicies: POLICIES });
    return useStore.getState().addPane(
      provider, "interactive", undefined, undefined, undefined, undefined, undefined, undefined, "terminal", MACHINE, codexInstance,
    );
  };

  it("is asked for with the instance's id, and Default without the field", async () => {
    const ws = await openSocket();
    authenticate(ws, USER, [CODEX_INSTANCES_CAPABILITY, "project_instances_v1"]);
    expect(addCodex(TEAM).success).toBe(true);
    expect(addCodex().success).toBe(true);
    const [named, plain] = sentFrames(ws, "add_pane");
    expect(named).toMatchObject({ provider: "codex", kind: "terminal", machine_id: MACHINE, codex_instance: TEAM });
    expect(validateClientMessage(named).valid).toBe(true);
    expect(plain).not.toHaveProperty("codex_instance");
  });

  it("is refused, not started on Default, by a server that would ignore the choice", async () => {
    const ws = await openSocket();
    authenticate(ws, USER, ["project_instances_v1"]);
    expect(addCodex(TEAM)).toMatchObject({ success: false, error: "Choosing a Codex login needs a newer APAS server." });
    expect(sentFrames(ws, "add_pane")).toEqual([]);
  });

  it("is a Codex terminal tab only", async () => {
    const ws = await openSocket();
    authenticate(ws, USER, [CODEX_INSTANCES_CAPABILITY, "project_instances_v1"]);
    expect(addCodex(TEAM, "claude").error).toBe("Only a Codex terminal tab can run on a named Codex login.");
    expect(sentFrames(ws, "add_pane")).toEqual([]);
  });

  it("keeps its id in the roster, and its id and its own limit as the session list sends them", async () => {
    const ws = await openSocket();
    authenticate(ws);
    useStore.setState({ sessionId: SID, isAttached: true });
    const pane = { pane_id: 4, mode: "interactive", kind: "terminal", provider: "codex", machine_id: MACHINE, codex_instance: TEAM };
    deliver(ws, { type: "pane_list", session_id: SID, panes: [pane, { ...pane, pane_id: 5, codex_instance: undefined }] });
    expect(useStore.getState().paneConfigs?.map((entry: PaneConfig) => entry.codex_instance)).toEqual([TEAM, undefined]);

    // As in the protocol's server-sessions-codex-instance.json. Pane 5 is on
    // the instance here, and pane 4 is not: the list is newer than the roster.
    const summary = { kind: "terminal", provider: "codex", is_working: false, awaiting_answer: false, machine_id: MACHINE, hostname: "zoo-005" };
    const limit = { window: "weekly", resets_at: "2027-01-03T09:00:00Z" };
    deliver(ws, {
      type: "sessions",
      sessions: [{
        id: SID, working_dir: "/workspace/project", hostname: "zoo-005", status: "active", is_active: true,
        panes: [{ ...summary, pane_id: 4 }, { ...summary, pane_id: 5, usage_limited: limit, codex_instance: TEAM }],
      }],
    });
    const [listed] = useStore.getState().sessions;
    expect(listed.panes?.map((entry) => [entry.pane_id, entry.codex_instance, entry.usage_limited])).toEqual([
      [4, undefined, undefined],
      [5, TEAM, limit],
    ]);
  });
});
