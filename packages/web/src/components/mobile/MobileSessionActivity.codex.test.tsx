import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { validateClientMessage } from "@apas/protocol";
import { useStore, type MachineWithProjects, type PaneConfig } from "@/lib/store";
import { writeSelectedPane } from "@/lib/mobileSelectedPane";
import { PROJECT_INSTANCES_CAPABILITY, type SessionInstance } from "@/lib/projectInstances";
import { CODEX_INSTANCES_CAPABILITY, CODEX_TAB_SIGNED_OUT_STATUS } from "@/lib/codexInstances";
import { connect, deliver, HOST, MACHINE, sendView, setPhone, SID, SPARE, TEAM, type Raw } from "@/components/codex/codexTestHarness";
import { MobileSessionActivity } from "./MobileSessionActivity";

/**
 * Codex logins on the phone's session screen, through the real store actions
 * and the protocol's golden view. Every frame is checked against the schema.
 */

vi.mock("@/components/tabs/TerminalPane", () => ({
  TerminalPane: ({ paneId }: { paneId: number }) => <div>Raw terminal pane {paneId}</div>,
}));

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

function open(pane: PaneConfig, { instances = RUNNING, machines = [machine(MACHINE, HOST, true)] } = {}, prepare = () => {}) {
  connect();
  setPhone(true);
  writeSelectedPane(SID, pane.pane_id);
  act(() => useStore.setState({
    isAttached: true,
    sessionId: SID,
    negotiatedCapabilities: new Set([PROJECT_INSTANCES_CAPABILITY, CODEX_INSTANCES_CAPABILITY]),
    sessions: [{
      id: SID, projectId: SID, status: "active", isActive: true, hostname: HOST, workingDir: "/work/project",
      gitRemote: "github.com/example/project", gitRemoteUrl: "https://github.com/example/project.git", instances,
    }],
    machines,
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
    loadSessionActivity: vi.fn(),
    loadPaneMessagesIfNeeded: vi.fn(),
    listMachines: vi.fn(),
    showToast: vi.fn(),
  }));
  prepare();
  return render(<MobileSessionActivity connected onBack={vi.fn()} onReconnect={vi.fn()} />);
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

const button = (name: string | RegExp) => screen.queryByRole("button", { name });
const notice = () => screen.queryByTestId("codex-tab-notice");
const sheet = () => screen.queryByRole("dialog", { name: "Add agent" });
function pickCodex() {
  fireEvent.click(button("Add agent")!);
  fireEvent.click(within(sheet()!).getByRole("button", { name: /^Codex/ }));
}

beforeEach(() => {
  Element.prototype.scrollIntoView = vi.fn();
  return () => setPhone(false);
});

describe("the phone's Add agent sheet", () => {
  it("creates a Codex agent with one tap, and no login in the frame, where there is no named login", () => {
    open(tab(), {}, () => sendView((view) => { view.instances = []; }));
    pickCodex();
    const [frame, ...more] = sent("add_pane");
    expect(more).toEqual([]);
    expect(frame).toMatchObject({ session_id: SID, provider: "codex", kind: "terminal", machine_id: MACHINE });
    expect(frame).not.toHaveProperty("codex_instance");
    expect(sheet()).toBeNull();
  });

  it("asks for the login first where there is one, and creates the agent on it", () => {
    open(tab(), {}, () => sendView());
    pickCodex();
    expect(sent("add_pane")).toEqual([]);
    expect(sheet()!.textContent).toContain("Codex terminal on zoo-005");
    expect(document.activeElement).toBe(sheet());
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    fireEvent.click(button("Create tab")!);
    expect(sent("add_pane")).toMatchObject([{ session_id: SID, machine_id: MACHINE, codex_instance: TEAM }]);
    expect(sheet()).toBeNull();
  });

  it("goes back to the profiles, and starts there when it is opened again", () => {
    open(tab(), {}, () => sendView());
    pickCodex();
    fireEvent.click(button("Back")!);
    expect(within(sheet()!).getByRole("button", { name: /^Claude/ })).toBeTruthy();
    fireEvent.click(within(sheet()!).getByRole("button", { name: /^Codex/ }));
    fireEvent.click(button("Close add agent")!);
    fireEvent.click(button("Add agent")!);
    expect(screen.queryByRole("region", { name: "Codex login" })).toBeNull();
  });

  it("offers the first login under the Codex profile, in a dialog that leaves the sheet open", () => {
    open(tab(), {}, () => sendView((view) => { view.instances = []; view.can_add = true; }));
    fireEvent.click(button("Add agent")!);
    fireEvent.click(button("Add a Codex login on zoo-005")!);
    const dialog = screen.getByRole("dialog", { name: /Codex logins/ });
    expect(within(dialog).getByRole("textbox")).toBeTruthy();
    // The backdrop of the dialog, not the sheet's.
    fireEvent.mouseDown(dialog.parentElement!);
    fireEvent.click(dialog.parentElement!);
    expect(screen.queryByRole("dialog", { name: /Codex logins/ })).toBeNull();
    expect(sheet()).toBeTruthy();
    expect(sent("add_pane")).toEqual([]);
  });

  it("creates nothing when the machine whose login was chosen can no longer take a tab", () => {
    open(tab(), {}, () => sendView());
    pickCodex();
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    act(() => useStore.setState({
      sessions: [{ ...useStore.getState().sessions[0], instances: [{ machineId: LAPTOP, hostname: "laptop", primary: true, runtimeAccess: true }] }],
      machines: [machine(LAPTOP, "laptop", true)],
    }));
    fireEvent.click(button("Create tab")!);
    expect(sent("add_pane")).toEqual([]);
    expect(screen.getByText("zoo-005 cannot take a new agent now. Nothing was created.")).toBeTruthy();
  });

  it("says so when Codex went missing on the machine meanwhile", () => {
    open(tab(), {}, () => sendView());
    pickCodex();
    const [entry] = useStore.getState().machines;
    act(() => useStore.setState({
      machines: [{ ...entry, machine: { ...entry.machine, providers: [{ provider: "codex", installed: false, canInstall: false }] } }],
    }));
    fireEvent.click(button("Create tab")!);
    expect(sent("add_pane")).toEqual([]);
    expect(screen.getByText("Codex is not installed on zoo-005.")).toBeTruthy();
  });

  it("keeps the chosen login through the clone's own confirmation", () => {
    open(tab(), {
      instances: [{ machineId: LAPTOP, hostname: "laptop", primary: true, runtimeAccess: true }],
      machines: [machine(LAPTOP, "laptop", true), machine(MACHINE, HOST, false)],
    }, () => sendView());
    fireEvent.click(button("Add agent")!);
    fireEvent.click(within(sheet()!).getByRole("radio", { name: /^zoo-005/ }));
    fireEvent.click(within(sheet()!).getByRole("button", { name: /^Codex/ }));
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    fireEvent.click(button("Create tab")!);
    fireEvent.click(button("Clone and start")!);
    const [clone] = sent("create_project_instance");
    expect(clone).toMatchObject({ machine_id: MACHINE, join_project_id: SID });
    expect(sent("add_pane")).toEqual([]);
    deliver({ type: "project_instance_created", request_id: clone.request_id, machine_id: MACHINE, project_id: SID });
    expect(sent("add_pane")).toMatchObject([{ session_id: SID, machine_id: MACHINE, codex_instance: TEAM }]);
  });
});

describe("the phone's screen of a tab on a named login", () => {
  it("names the login, and says nothing on a Default tab", () => {
    const { unmount } = open(tab(TEAM), {}, () => sendView());
    expect(screen.getByText("Team login").parentElement!.textContent).toBe("Codex login: Team login");
    expect(notice()).toBeNull();
    unmount();

    open(tab(), {}, () => sendView());
    expect(screen.queryByText(/^Codex login/)).toBeNull();
    // Nor does it fetch a Default tab's screen.
    expect(sent("terminal_attach")).toEqual([]);
  });

  it("learns from the server that the tab stopped, and goes through the sign-in to the reboot sheet", () => {
    open(tab(SPARE), {}, () => sendView());
    expect(sent("terminal_attach")).toMatchObject([{ session_id: SID, pane_id: 10 }]);
    deliver({
      type: "terminal_snapshot", session_id: SID, pane_id: 10, data_b64: "", seq: 0, truncated: false,
      lifecycle: "exited", status: CODEX_TAB_SIGNED_OUT_STATUS,
    });
    expect(notice()!.textContent).toContain(CODEX_TAB_SIGNED_OUT_STATUS);
    fireEvent.click(button("Sign in to Spare")!);
    expect(screen.getByRole("dialog", { name: "Sign in to Codex on zoo-005" })).toBeTruthy();
    sendView((_, instances) => Object.assign(instances[SPARE], signedInByMe));
    fireEvent.click(button("Done")!);

    fireEvent.click(button("Reboot this tab's agent")!);
    expect(sent("reboot_pane")).toEqual([]);
    fireEvent.click(within(screen.getByRole("dialog", { name: "Reboot Codex 1" })).getByRole("button", { name: "Reboot pane" }));
    expect(sent("reboot_pane")).toMatchObject([{ session_id: SID, pane_id: 10 }]);
  });

  it("gives only the machine's reason while the machine does not run the project", () => {
    open(tab(SPARE), {
      instances: [{ machineId: LAPTOP, hostname: "laptop", primary: true, runtimeAccess: true }],
      machines: [machine(LAPTOP, "laptop", true), machine(MACHINE, HOST, true, false)],
    }, () => sendView());
    expect(notice()).toBeNull();
    expect(screen.getAllByText(/zoo-005 is not running this project/).length).toBeGreaterThan(0);
  });
});
