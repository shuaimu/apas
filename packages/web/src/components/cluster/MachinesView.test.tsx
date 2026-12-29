import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useStore, type MachineWithProjects } from "@/lib/store";
import { connect, HOST, MACHINE, sendView, sentChanges, SPARE } from "@/components/codex/codexTestHarness";
import { MachinesView } from "./MachinesView";

/** The Machines page's Codex logins section, for an owner and in a shared cluster. */

const OTHER = "50000000-0000-4000-8000-000000000006";

function machine(machineId: string, hostname: string): MachineWithProjects {
  return { machine: { machineId, hostname, os: "linux", arch: "x86_64" }, projects: [], clusterAccess: "owner", daemonConnected: true };
}

function open({ sharedView = false, machines = [machine(MACHINE, HOST), machine(OTHER, "zoo-006")] } = {}) {
  return render(
    <MachinesView
      machines={machines}
      sharedView={sharedView}
      latestVersion={null}
      connected
      pendingInstances={{}}
      registrationTarget={null}
      stoppedOpen={() => false}
      onToggleStopped={vi.fn()}
      canRebootAll={false}
      onReboot={vi.fn()}
      onRebootAll={vi.fn()}
      openStateSupported
      projectMachines={machines}
      onOpen={vi.fn()}
      onClose={vi.fn()}
      setMachineDeepseekConfig={vi.fn()}
      requestConfirm={vi.fn()}
    />,
  );
}

const section = () => screen.queryByRole("heading", { name: "Codex logins" });
const block = (hostname: string) => screen.getByRole("group", { name: `Codex logins of ${hostname}` });

beforeEach(connect);

describe("the Machines page's Codex logins", () => {
  it("is not there on a server without named logins", () => {
    act(() => useStore.setState({ negotiatedCapabilities: new Set() }));
    open();
    expect(section()).toBeNull();
    expect(screen.getByRole("heading", { name: "DeepSeek keys" })).toBeTruthy();
  });

  it("is not there without a machine", () => {
    open({ machines: [] });
    expect(section()).toBeNull();
  });

  it.each([["the owner's own cluster", false], ["a shared cluster", true]])("has one block per machine in %s", (_, sharedView) => {
    sendView();
    open({ sharedView });
    expect(section()).toBeTruthy();
    expect(within(block(HOST)).getByRole("list", { name: `Codex logins on ${HOST}` }).textContent).toContain("Team login");
    expect(block("zoo-006").textContent).toContain("zoo-006 has not reported its Codex logins yet.");
    // Keys stay the owner's.
    expect(screen.queryByRole("heading", { name: "DeepSeek keys" }) !== null).toBe(!sharedView);
  });

  it("signs in without naming a session: the page reaches the machine by itself", () => {
    sendView();
    open();
    fireEvent.click(within(block(HOST)).getByRole("button", { name: "Sign in to Spare" }));
    fireEvent.click(screen.getByRole("button", { name: "I understand, get a code" }));
    const [change] = sentChanges();
    expect(change).toMatchObject({ machine_id: MACHINE, action: { type: "sign_in", instance_id: SPARE } });
    expect(change.session_id ?? null).toBeNull();
  });
});
