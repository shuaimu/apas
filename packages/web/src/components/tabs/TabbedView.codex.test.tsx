import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { validateClientMessage } from "@apas/protocol";
import { paneKey, useStore, type MachineWithProjects, type PaneConfig } from "@/lib/store";
import { PROJECT_INSTANCES_CAPABILITY, type SessionInstance } from "@/lib/projectInstances";
import { CODEX_INSTANCES_CAPABILITY, CODEX_TAB_SIGNED_OUT_STATUS } from "@/lib/codexInstances";
import { connect, deliver, HOST, MACHINE, sendView, SID, SPARE, TEAM, type Raw } from "@/components/codex/codexTestHarness";
import { TabbedView } from "./TabbedView";

/**
 * Codex tabs in the desktop project view, through the real store actions and
 * the protocol's golden view. Every frame is checked against the schema.
 */

vi.mock("./TerminalPane", () => ({
  TerminalPane: ({ paneId }: { paneId: number }) => <div data-testid={`terminal-pane-${paneId}`} />,
}));

const CLI = "cli-codex";
const LAPTOP = "50000000-0000-4000-8000-000000000007";
const signedInByMe = { state: "signed_in", signed_in_by_me: true, can_sign_in: false, can_sign_out: true };

function tab(codexInstance?: string): PaneConfig {
  return {
    pane_id: 10, provider: "codex", mode: "interactive", kind: "terminal", session_id: `${SID}-10`,
    is_paused: false, label: "Codex 1", machine_id: MACHINE, hostname: HOST, codex_instance: codexInstance,
  };
}

function machine(machineId: string, hostname: string, registered: boolean, isRunning = true): MachineWithProjects {
  return {
    machine: { machineId, hostname, os: "linux", arch: "x86_64" },
    projects: registered ? [{ projectId: SID, path: "/work/project", isRunning }] : [],
    clusterAccess: "owner",
    daemonConnected: true,
    projectInstancesAvailable: true,
  };
}

const RUNNING: SessionInstance[] = [{ machineId: MACHINE, hostname: HOST, primary: true, runtimeAccess: true }];

function seed(pane: PaneConfig, { instances = RUNNING, machines = [machine(MACHINE, HOST, true)] } = {}) {
  connect();
  localStorage.setItem(`apas_layout_${CLI}_active_tab`, String(pane.pane_id));
  act(() => useStore.setState({
    isAttached: true,
    isDualPane: true,
    sessionId: SID,
    cliClientId: CLI,
    negotiatedCapabilities: new Set([PROJECT_INSTANCES_CAPABILITY, CODEX_INSTANCES_CAPABILITY]),
    sessions: [{
      id: SID, projectId: SID, status: "active", isActive: true, hostname: HOST, workingDir: "/work/project",
      gitRemote: "github.com/example/project", gitRemoteUrl: "https://github.com/example/project.git", instances,
    }],
    machines,
    usageLimits: new Map([[CLI, { codex: { sevenDay: { utilization: 0.77 } } }]]),
    projectPolicies: {
      [SID]: {
        teamAvailable: false,
        allowedLaunchProfiles: ["terminal:claude:official:default", "terminal:codex:official:default"],
        version: 1,
        projectSuspended: false,
        noncompliantPaneIds: [],
      },
    },
    paneConfigs: [pane],
    paneListReceived: true,
    paneMessages: { [paneKey(pane.pane_id)]: [] },
    loadPaneMessagesIfNeeded: vi.fn(),
    listMachines: vi.fn(),
    showToast: vi.fn(),
  }));
}

function sent(type: string): Raw[] {
  return (useStore.getState().ws!.send as Mock).mock.calls
    .map(([raw]) => JSON.parse(String(raw)) as Raw)
    .filter((frame) => frame.type === type)
    .map((frame) => {
      expect(validateClientMessage(frame).errors).toEqual([]);
      return frame;
    });
}

const button = (name: string) => screen.queryByRole("button", { name });
const notice = () => screen.queryByTestId("codex-tab-notice");
function pickCodex() {
  fireEvent.click(screen.getByTitle("New tab"));
  fireEvent.click(screen.getByRole("button", { name: "CodexCodex" }));
}

beforeEach(() => { Element.prototype.scrollIntoView = vi.fn(); });
afterEach(() => { vi.restoreAllMocks(); });

describe("a new Codex tab", () => {
  it("is created with one click, and no login in the frame, where there is no named login", () => {
    seed(tab());
    sendView((view) => { view.instances = []; view.can_add = true; });
    render(<TabbedView />);
    pickCodex();
    const [frame, ...more] = sent("add_pane");
    expect(more).toEqual([]);
    expect(frame).toMatchObject({ session_id: SID, provider: "codex", kind: "terminal", machine_id: MACHINE });
    expect(frame).not.toHaveProperty("codex_instance");
  });

  it("starts on the chosen login, on the machine that has it", () => {
    seed(tab());
    sendView();
    render(<TabbedView />);
    pickCodex();
    expect(sent("add_pane")).toEqual([]);
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    fireEvent.click(button("Create tab")!);
    expect(sent("add_pane")).toMatchObject([{ session_id: SID, machine_id: MACHINE, codex_instance: TEAM }]);
  });

  it("keeps the chosen login through a clone onto the machine", () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    seed(tab(), {
      instances: [{ machineId: LAPTOP, hostname: "laptop", primary: true, runtimeAccess: true }],
      machines: [machine(LAPTOP, "laptop", true), machine(MACHINE, HOST, false)],
    });
    sendView();
    render(<TabbedView />);
    fireEvent.click(screen.getByTitle("New tab"));
    fireEvent.click(within(screen.getByRole("group", { name: "Run on" })).getByRole("radio", { name: /^zoo-005/ }));
    fireEvent.click(screen.getByRole("button", { name: "CodexCodex" }));
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    fireEvent.click(button("Create tab")!);
    const [clone] = sent("create_project_instance");
    expect(clone).toMatchObject({ machine_id: MACHINE, join_project_id: SID });
    expect(sent("add_pane")).toEqual([]);
    deliver({ type: "project_instance_created", request_id: clone.request_id, machine_id: MACHINE, project_id: SID });
    expect(sent("add_pane")).toMatchObject([{ session_id: SID, machine_id: MACHINE, codex_instance: TEAM }]);
  });
});

describe("a machine that has not reported its logins yet", () => {
  // Just after a machine reconnects the server knows its logins less than the
  // page does. It says so, and nothing is sent again by itself.
  const NOT_YET = "zoo-005 has not reported its Codex instances yet. Try again in a moment.";

  it("is named as the server names it, for a new tab, a sign-in and a reboot", () => {
    vi.spyOn(window, "confirm").mockReturnValue(true);
    vi.spyOn(console, "error").mockImplementation(() => {});
    seed(tab(SPARE));
    sendView();
    render(<TabbedView />);
    pickCodex();
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    fireEvent.click(button("Create tab")!);
    const [add] = sent("add_pane");
    deliver({ type: "add_pane_result", session_id: SID, request_id: add.request_id, machine_id: MACHINE, status: "failed", error: NOT_YET });
    expect(screen.getByRole("status", { name: "New tab launches" }).textContent).toContain(NOT_YET);
    expect(sent("add_pane")).toHaveLength(1);

    fireEvent.click(button("Sign in to Spare")!);
    fireEvent.click(button("I understand, get a code")!);
    const [change] = sent("change_codex_instance");
    deliver({ type: "codex_instance_receipt", machine_id: MACHINE, request_id: change.request_id, accepted: false, reason: NOT_YET });
    expect(within(screen.getByRole("dialog")).getByRole("alert").textContent).toBe(NOT_YET);
    expect(sent("change_codex_instance")).toHaveLength(1);
    sendView((_, instances) => Object.assign(instances[SPARE], signedInByMe));
    fireEvent.click(button("Done")!);

    deliver({ type: "terminal_exited", session_id: SID, pane_id: 10, status: CODEX_TAB_SIGNED_OUT_STATUS });
    fireEvent.click(button("Reboot this tab's agent")!);
    deliver({ type: "error", message: NOT_YET });
    expect(useStore.getState().showToast).toHaveBeenLastCalledWith(NOT_YET, "error");
    // The tab still needs it, so it can be asked for again.
    expect(button("Reboot this tab's agent")).toBeTruthy();
    expect(sent("reboot_pane")).toHaveLength(1);
  });
});

describe("a tab on a named login", () => {
  it("shows its login's name and that login's usage, not the machine's own", () => {
    seed(tab(TEAM));
    // The golden view's five-hour window has a date, which passes.
    sendView((_, instances) => { instances[TEAM].limits = { seven_day: { utilization: 0.42 } }; });
    render(<TabbedView />);
    const login = screen.getByTitle('This tab runs on the Codex login "Team login".');
    expect(login.textContent).toBe("Codex loginTeam login");
    const usage = screen.getByText("Codex Usage").parentElement!;
    expect(usage.textContent).toContain("42%");
    expect(usage.textContent).not.toContain("77%");
    expect(notice()).toBeNull();
  });

  it("shows no usage rather than the wrong one to someone without the list", () => {
    seed(tab(TEAM));
    render(<TabbedView />);
    expect(screen.queryByText("Codex login")).toBeNull();
    expect(screen.queryByText("Codex Usage")).toBeNull();
  });

  it("leaves a Default tab's toolbar as it was", () => {
    seed(tab());
    sendView();
    render(<TabbedView />);
    expect(screen.queryByText("Codex login")).toBeNull();
    expect(screen.getByText("Codex Usage").parentElement!.textContent).toContain("77%");
    expect(notice()).toBeNull();
  });

  it("goes from signed out, through the sign-in, to a confirmed reboot", () => {
    const confirmed = vi.spyOn(window, "confirm").mockReturnValue(false);
    seed(tab(SPARE));
    sendView();
    render(<TabbedView />);
    deliver({ type: "terminal_exited", session_id: SID, pane_id: 10, status: CODEX_TAB_SIGNED_OUT_STATUS });
    expect(notice()!.textContent).toContain(CODEX_TAB_SIGNED_OUT_STATUS);
    fireEvent.click(button("Sign in to Spare")!);
    fireEvent.click(button("I understand, get a code")!);
    expect(sent("change_codex_instance")).toMatchObject([
      { session_id: SID, machine_id: MACHINE, action: { type: "sign_in", instance_id: SPARE } },
    ]);
    sendView((_, instances) => Object.assign(instances[SPARE], signedInByMe));
    fireEvent.click(button("Done")!);

    fireEvent.click(button("Reboot this tab's agent")!);
    expect(confirmed).toHaveBeenCalledTimes(1);
    expect(sent("reboot_pane")).toEqual([]);
    confirmed.mockReturnValue(true);
    fireEvent.click(button("Reboot this tab's agent")!);
    expect(sent("reboot_pane")).toMatchObject([{ session_id: SID, pane_id: 10 }]);
  });

  it("gives only the machine's reason while the machine does not run the project", () => {
    seed(tab(SPARE), {
      instances: [{ machineId: LAPTOP, hostname: "laptop", primary: true, runtimeAccess: true }],
      machines: [machine(LAPTOP, "laptop", true), machine(MACHINE, HOST, true, false)],
    });
    sendView();
    render(<TabbedView />);
    expect(notice()).toBeNull();
    expect(screen.getAllByText(/zoo-005 is not running this project/).length).toBeGreaterThan(0);
  });
});
