import { act, fireEvent, render, screen } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useStore, type PaneConfig } from "@/lib/store";
import { CODEX_TAB_DELETED_STATUS, CODEX_TAB_SIGNED_OUT_STATUS } from "@/lib/codexInstances";
import { deliver, connect, HOST, MACHINE, MINE, sendNoAccess, sendView, SID, SPARE, TEAM, type Raw } from "@/components/codex/codexTestHarness";
import { CodexTabLoginNotice, useCodexTabExits, useCodexTabLoginName } from "./CodexTabLogin";

/**
 * A tab on a named Codex login: what it says when that login is signed out or
 * gone, what it offers, and how it learns that its terminal ended.
 */

const onReboot = vi.fn();

function codexTab(codexInstance: string | undefined, overrides: Partial<PaneConfig> = {}): PaneConfig {
  return {
    pane_id: 7,
    provider: "codex",
    mode: "interactive",
    kind: "terminal",
    session_id: "codex-7",
    is_paused: false,
    machine_id: MACHINE,
    hostname: HOST,
    codex_instance: codexInstance,
    ...overrides,
  };
}

function Tab({ pane, attach, hidden }: { pane: PaneConfig; attach?: boolean; hidden?: boolean }) {
  const exits = useCodexTabExits([pane], attach ? pane.pane_id : undefined);
  const name = useCodexTabLoginName(pane);
  return (
    <>
      <p data-testid="name">{name}</p>
      <CodexTabLoginNotice pane={pane} sessionId={SID} hostname={HOST} exitStatus={exits[pane.pane_id]} hidden={hidden} onReboot={onReboot} />
    </>
  );
}

const notice = () => screen.queryByTestId("codex-tab-notice");
const button = (name: string | RegExp) => screen.queryByRole("button", { name });
const terminal = (type: string, fields: Raw = {}) => deliver({ type, session_id: SID, pane_id: 7, ...fields });
const attaches = () => (useStore.getState().ws!.send as ReturnType<typeof vi.fn>).mock.calls
  .map(([raw]) => JSON.parse(String(raw)) as Raw).filter((frame) => frame.type === "terminal_attach");
const signedInByMe = { state: "signed_in", signed_in_by_me: true, can_sign_in: false, can_sign_out: true };

beforeEach(() => {
  connect();
  useStore.setState({ sessionId: SID, isAttached: true });
  onReboot.mockReset();
});

describe("a tab on a named Codex login", () => {
  it("has a name and no notice while its login is signed in", () => {
    sendView();
    render(<Tab pane={codexTab(TEAM)} />);
    expect(screen.getByTestId("name").textContent).toBe("Team login");
    expect(notice()).toBeNull();
  });

  it("offers Sign in on a signed-out login, then the reboot the tab still needs", () => {
    sendView();
    render(<Tab pane={codexTab(SPARE)} />);
    terminal("terminal_exited", { status: CODEX_TAB_SIGNED_OUT_STATUS });
    expect(notice()!.textContent).toContain(CODEX_TAB_SIGNED_OUT_STATUS);
    expect(button("Reboot this tab's agent")).toBeNull();
    fireEvent.click(button("Sign in to Spare")!);
    expect(screen.getByRole("dialog", { name: `Sign in to Codex on ${HOST}` })).toBeTruthy();

    // The machine reports the sign-in. The result stays on screen, and the
    // tab behind it now needs its agent rebooted.
    sendView((_, instances) => Object.assign(instances[SPARE], signedInByMe));
    expect(screen.getByRole("dialog")).toBeTruthy();
    expect(notice()!.textContent).toContain('"Spare" is signed in again: Signed in by you.');
    fireEvent.click(button("Done")!);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(onReboot).not.toHaveBeenCalled();
    fireEvent.click(button("Reboot this tab's agent")!);
    expect(onReboot).toHaveBeenCalledTimes(1);

    // The new agent runs.
    terminal("terminal_state", { instance_id: "pty-2", lifecycle: "running" });
    expect(notice()).toBeNull();
  });

  it("offers Sign in only where the server lets this person", () => {
    sendView((_, instances) => Object.assign(instances[SPARE], { can_sign_in: false }));
    render(<Tab pane={codexTab(SPARE)} />);
    expect(notice()!.textContent).toBe(CODEX_TAB_SIGNED_OUT_STATUS);
    expect(notice()!.querySelector("button")).toBeNull();
  });

  it("continues this person's own sign-in, and says when someone else is signing in", () => {
    sendView();
    const { rerender } = render(<Tab pane={codexTab(MINE)} />);
    fireEvent.click(button("Continue signing in to Mine")!);
    expect(screen.getByRole("dialog").textContent).toContain("WXYZ-12345");

    sendView((_, instances) => Object.assign(instances[SPARE], { signing_in: { mine: false }, can_sign_in: false }));
    rerender(<Tab pane={codexTab(SPARE)} />);
    expect(notice()!.textContent).toContain("Someone is signing in to it now.");
  });

  it("says that a deleted login's tab can only be closed", () => {
    sendView((view) => { view.instances = []; });
    render(<Tab pane={codexTab(SPARE)} />);
    expect(notice()!.textContent).toBe(CODEX_TAB_DELETED_STATUS);
    expect(notice()!.querySelector("button")).toBeNull();
  });

  it("does not take a list that says nothing for a deleted login", () => {
    sendView((view) => { view.instances = []; view.supported = false; });
    render(<Tab pane={codexTab(SPARE)} />);
    expect(notice()).toBeNull();
    sendView((view) => { view.instances = []; view.unavailable_reason = "Its home directory is shared."; });
    expect(notice()).toBeNull();
    sendNoAccess();
    expect(notice()).toBeNull();
  });

  it("repeats the machine's reason, without a control, to someone without its list", () => {
    render(<Tab pane={codexTab(SPARE)} />);
    expect(notice()).toBeNull();
    terminal("terminal_exited", { status: CODEX_TAB_SIGNED_OUT_STATUS });
    expect(notice()!.textContent).toBe(CODEX_TAB_SIGNED_OUT_STATUS);
    expect(notice()!.querySelector("button")).toBeNull();
    expect(screen.getByTestId("name").textContent).toBe("");
  });

  it("keeps an open sign-in while the list is gone and while another reason hides the notice", () => {
    sendView();
    const pane = codexTab(SPARE);
    const { rerender } = render(<Tab pane={pane} />);
    fireEvent.click(button("Sign in to Spare")!);
    act(() => useStore.setState({ codexInstances: {} }));
    rerender(<Tab pane={pane} hidden />);
    expect(notice()).toBeNull();
    expect(screen.getByRole("dialog")).toBeTruthy();
    sendView();
    rerender(<Tab pane={pane} />);
    expect(button("I understand, get a code")).toBeTruthy();
  });

  it("says nothing about an exit that is not about the login", () => {
    sendView();
    render(<Tab pane={codexTab(TEAM)} />);
    terminal("terminal_exited", { status: "exit code 1" });
    expect(notice()).toBeNull();
  });

  it("ignores the end of a terminal that has been replaced", () => {
    sendView();
    render(<Tab pane={codexTab(TEAM)} />);
    terminal("terminal_state", { instance_id: "pty-2", lifecycle: "running" });
    terminal("terminal_exited", { instance_id: "pty-1", status: CODEX_TAB_SIGNED_OUT_STATUS });
    expect(notice()).toBeNull();
  });

  it("asks how the tab's terminal ended once per connection, for a named login only", () => {
    sendView();
    const { rerender } = render(<Tab pane={codexTab(TEAM)} attach />);
    expect(attaches()).toEqual([{ type: "terminal_attach", session_id: SID, pane_id: 7 }]);
    terminal("terminal_snapshot", { data_b64: "", seq: 0, truncated: false, lifecycle: "exited", status: CODEX_TAB_SIGNED_OUT_STATUS });
    expect(notice()!.textContent).toContain('"Team login" is signed in again: Signed in by colleague@example.com.');
    rerender(<Tab pane={codexTab(TEAM)} attach />);
    expect(attaches()).toHaveLength(1);

    act(() => useStore.setState({ isAttached: false }));
    act(() => useStore.setState({ isAttached: true }));
    expect(attaches()).toHaveLength(2);
  });

  it("does nothing for a Codex tab on Default or a tab of another provider", () => {
    sendView();
    const { rerender } = render(<Tab pane={codexTab(undefined)} attach />);
    terminal("terminal_exited", { status: CODEX_TAB_SIGNED_OUT_STATUS });
    expect(notice()).toBeNull();
    expect(screen.getByTestId("name").textContent).toBe("");
    rerender(<Tab pane={codexTab(TEAM, { provider: "claude" })} attach />);
    expect(notice()).toBeNull();
    expect(screen.getByTestId("name").textContent).toBe("");
    expect(attaches()).toEqual([]);
  });
});
