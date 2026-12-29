import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "@/lib/store";
import { CODEX_NO_ACCESS_TEXT } from "@/lib/codexInstances";
import { CodexInstancesDialog, CodexInstancesPanel } from "./CodexInstancesPanel";
import {
  answerLast, connect, goOffline, HOST, MACHINE, MINE, sendNoAccess, sendView, sentChanges, setPhone, SPARE, TEAM, type Raw,
} from "./codexTestHarness";

const open = (props: { startAdding?: boolean } = {}) =>
  render(<CodexInstancesPanel machineId={MACHINE} hostname={HOST} {...props} />);
const button = (name: string | RegExp) => screen.queryByRole("button", { name });
const row = (instanceId: string) => document.querySelector<HTMLElement>(`[data-codex-instance="${instanceId}"]`);
const FLAGS = ["can_sign_in", "can_cancel", "can_sign_out", "can_rename", "can_delete"];

function onlyFlag(instance: Raw, flag?: string) {
  for (const name of FLAGS) instance[name] = name === flag;
}

beforeEach(connect);
afterEach(() => {
  vi.useRealTimers();
  setPhone(false);
});

describe("CodexInstancesPanel", () => {
  it("shows whose login each one is, its account, limits and tabs", () => {
    sendView((_, instances) => { delete ((instances[TEAM].limits as Raw).five_hour as Raw).resets_at; });
    open();
    const team = row(TEAM)?.textContent;
    expect(team).toContain("Signed in by colleague@example.com · 2 running tabs");
    expect(team).toContain("ChatGPT: colleague@example.net, Plus plan");
    expect(team).toContain("42% of the 5-hour limit used");
    expect(row(SPARE)?.textContent).toContain("Signed out · No running tabs");
    // The code is on the sign-in screen, never in the list.
    expect(document.body.textContent).not.toContain("WXYZ");
  });

  it("shows each control from its own flag and from nothing else", () => {
    const controls: Record<string, string> = {
      can_sign_in: "Sign in to Team login",
      can_cancel: "Cancel the sign-in to Team login",
      can_sign_out: "Sign out Team login",
      can_rename: "Rename Team login",
      can_delete: "Delete Team login",
    };
    // An owner's view, and a login this person signed in: neither may bring a
    // control the server did not allow.
    const base = (view: Raw, instances: Record<string, Raw>) => {
      Object.assign(view, { is_owner: true, can_add: false });
      Object.assign(instances[TEAM], { signed_in_by_me: true });
    };
    sendView((view, instances) => { base(view, instances); onlyFlag(instances[TEAM]); });
    open();
    expect(within(row(TEAM)!).queryAllByRole("button")).toEqual([]);
    expect(button("Add a login")).toBeNull();
    for (const [flag, name] of Object.entries(controls)) {
      sendView((view, instances) => { base(view, instances); onlyFlag(instances[TEAM], flag); });
      expect(within(row(TEAM)!).getAllByRole("button").map((control) => control.getAttribute("aria-label")), flag).toEqual([name]);
    }
    sendView((view) => { Object.assign(view, { is_owner: false, can_add: true }); });
    expect(button("Add a login")).not.toBeNull();
  });

  it("keeps no view, no access, no logins, an offline and an older machine apart", () => {
    open();
    expect(screen.getByRole("status").textContent).toBe(`${HOST} has not reported its Codex logins yet.`);
    sendNoAccess();
    expect(screen.getByRole("status").textContent).toBe(CODEX_NO_ACCESS_TEXT);
    sendView((view) => { view.instances = []; });
    expect(document.body.textContent).toBe("No named Codex logins. Codex tabs use Default: owner@example.com's login on zoo-005.");
    sendView((view) => { Object.assign(view, { instances: [], supported: false }); });
    expect(document.body.textContent).toBe(`${HOST} runs an older APAS that cannot keep named Codex logins. Reboot ${HOST} to update it.`);
    sendView((view) => { view.online = false; });
    expect(screen.getByRole("status").textContent).toContain(`${HOST} is offline. This is the last list it reported`);
    expect(row(TEAM)).not.toBeNull();
    sendView((view) => { Object.assign(view, { instances: [], unavailable_reason: "No private local storage on zoo-005." }); });
    expect(screen.getByRole("status").textContent).toBe("No private local storage on zoo-005.");
    act(() => useStore.setState({ codexInstances: {}, negotiatedCapabilities: new Set() }));
    expect(screen.getByRole("status").textContent).toBe("This APAS server does not support named Codex logins.");
  });

  it("asks before a sign-out, naming the tabs that stop, and sends one request", () => {
    sendView((_, instances) => { instances[TEAM].can_sign_out = true; });
    open();
    fireEvent.click(button("Sign out Team login")!);
    const dialog = screen.getByRole("dialog", { name: "Sign out Team login?" });
    expect(dialog.textContent).toContain("2 tabs on zoo-005 stop. To be sure, also end the session in ChatGPT's security settings.");
    fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));
    expect(sentChanges()).toEqual([]);

    fireEvent.click(button("Sign out Team login")!);
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Sign out" }));
    expect(sentChanges().map((frame) => frame.action)).toEqual([{ type: "sign_out", instance_id: TEAM }]);
    expect((button("Sign out Team login") as HTMLButtonElement).disabled).toBe(true);

    answerLast();
    expect(row(TEAM)?.textContent).toContain("zoo-005 is signing it out. Its tabs stop first.");
    // Each tab that ends brings a view. It is not over before the login is.
    sendView((_, instances) => { Object.assign(instances[TEAM], { can_sign_out: true, running_tabs: 1 }); });
    expect(row(TEAM)?.textContent).toContain("is signing it out");
    sendView((_, instances) => { Object.assign(instances[TEAM], { state: "signed_out", running_tabs: 0, signed_in_by_email: undefined }); });
    expect(row(TEAM)?.textContent).toContain("Signed out");
    expect(row(TEAM)?.textContent).not.toContain("is signing it out");
    // Signed in again by someone: the old answer must not come back.
    sendView();
    expect(row(TEAM)?.textContent).not.toContain("is signing it out");
  });

  it("shows why a sign-out failed, and the login as still signed in", () => {
    sendView((_, instances) => { instances[TEAM].can_sign_out = true; });
    open();
    fireEvent.click(button("Sign out Team login")!);
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Sign out" }));
    answerLast();
    sendView((_, instances) => { Object.assign(instances[TEAM], { can_sign_out: true, failure: "The stored login could not be removed." }); });
    expect(within(row(TEAM)!).getByRole("alert").textContent).toBe("The stored login could not be removed.");
    expect(row(TEAM)?.textContent).toContain("Signed in by");
    expect(row(TEAM)?.textContent).not.toContain("is signing it out");
  });

  it("asks before a delete, and does not claim that APAS's history goes", () => {
    sendView((_, instances) => { instances[TEAM].can_delete = true; });
    open();
    fireEvent.click(button("Delete Team login")!);
    const dialog = screen.getByRole("dialog", { name: "Delete Team login?" });
    expect(dialog.textContent).toContain("2 tabs on zoo-005 stop.");
    expect(dialog.textContent).toContain("The history in APAS stays.");
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete" }));
    expect(sentChanges().map((frame) => frame.action)).toEqual([{ type: "delete", instance_id: TEAM }]);
    answerLast();
    expect(row(TEAM)?.textContent).toContain("zoo-005 is deleting it.");
    sendView((view) => { view.instances = (view.instances as Raw[]).slice(1); });
    expect(row(TEAM)).toBeNull();
  });

  it("renames, and keeps the form with the reason when the name is taken", () => {
    sendView((_, instances) => { instances[TEAM].can_rename = true; });
    open();
    fireEvent.click(button("Rename Team login")!);
    const field = screen.getByLabelText("New name for Team login") as HTMLInputElement;
    expect(document.activeElement).toBe(field);
    fireEvent.change(field, { target: { value: "Default" } });
    fireEvent.click(button("Rename")!);
    expect(screen.getByRole("alert").textContent).toContain("Choose another name.");
    expect(sentChanges()).toEqual([]);

    fireEvent.change(field, { target: { value: " spare " } });
    fireEvent.click(button("Rename")!);
    expect(sentChanges().map((frame) => frame.action)).toEqual([{ type: "rename", instance_id: TEAM, name: "spare" }]);
    answerLast({ accepted: false, reason: "zoo-005 already has a Codex login with this name." });
    expect(screen.getByRole("alert").textContent).toBe("zoo-005 already has a Codex login with this name.");
    expect(field.value).toBe(" spare ");

    fireEvent.change(field, { target: { value: "Second" } });
    fireEvent.click(button("Rename")!);
    answerLast();
    expect(screen.queryByLabelText("New name for Team login")).toBeNull();
    expect(row(TEAM)?.textContent).toContain("Renamed to \"Second\".");
  });

  it("adds a login, and follows a request whose form was closed", () => {
    sendView((view) => { Object.assign(view, { can_add: true, instances: [] }); });
    open({ startAdding: true });
    const field = screen.getByLabelText("Name for the new login");
    expect(document.activeElement).toBe(field);
    fireEvent.click(button("Add")!);
    expect(screen.getByRole("alert").textContent).toBe("Give the Codex login a name.");
    fireEvent.change(field, { target: { value: "Team login" } });
    fireEvent.click(button("Add")!);
    expect(sentChanges()).toMatchObject([{ machine_id: MACHINE, action: { type: "add", name: "Team login" } }]);
    expect(sentChanges()[0]).not.toHaveProperty("session_id");

    fireEvent.click(button("Cancel")!);
    expect(screen.getByRole("status").textContent).toBe("Adding…");
    answerLast({ accepted: false, reason: "zoo-005 already has 20 Codex logins." });
    expect(screen.getByRole("alert").textContent).toBe("zoo-005 already has 20 Codex logins.");
  });

  it("opens the notice, and never asks for a code itself", () => {
    sendView();
    open();
    fireEvent.click(button("Sign in to Spare")!);
    expect(screen.getByRole("dialog", { name: `Sign in to Codex on ${HOST}` }).textContent).toContain("Read this first.");
    expect(sentChanges()).toEqual([]);
    fireEvent.click(button("Close")!);
    fireEvent.click(button("Continue signing in to Mine")!);
    expect(screen.getByLabelText("Sign-in code").textContent).toBe("WXYZ-12345");
  });

  it("says that nothing was sent while the page is offline", () => {
    sendView();
    open();
    goOffline();
    fireEvent.click(button("Cancel the sign-in to Mine")!);
    expect(within(row(MINE)!).getByRole("alert").textContent).toBe("Not connected to the server. Nothing was sent.");
    expect(sentChanges()).toEqual([]);
  });

  it("still says that a change is not confirmed after the page has reconnected", () => {
    vi.useFakeTimers();
    sendView();
    open();
    fireEvent.click(button("Cancel the sign-in to Mine")!);
    act(() => { vi.advanceTimersByTime(25_000); });
    const text = `${HOST} did not confirm the change. Check the list before trying again.`;
    expect(within(row(MINE)!).getByRole("alert").textContent).toBe(text);
    // A new connection starts without views, so the rows go away in between.
    act(() => useStore.setState({ codexInstances: {} }));
    expect(row(MINE)).toBeNull();
    sendView();
    expect(within(row(MINE)!).getByRole("alert").textContent).toBe(text);
    expect(sentChanges()).toHaveLength(1);
  });

  it("forgets its answered requests when it closes", () => {
    sendView();
    const { unmount } = open();
    fireEvent.click(button("Cancel the sign-in to Mine")!);
    answerLast({ accepted: false, reason: "No." });
    expect(Object.keys(useStore.getState().codexInstanceRequests)).toHaveLength(1);
    unmount();
    expect(useStore.getState().codexInstanceRequests).toEqual({});
  });

  it("is a dialog, with fields and buttons a finger can hit on the phone layout", () => {
    setPhone(true);
    sendView((view, instances) => { view.can_add = true; onlyFlag(instances[TEAM], "can_delete"); });
    const onClose = vi.fn();
    render(<CodexInstancesDialog machineId={MACHINE} hostname={HOST} startAdding onClose={onClose} />);
    const dialog = screen.getByRole("dialog", { name: `Codex logins on ${HOST}` });
    // jsdom lays nothing out: 44px is `h-11`, and 16px is `text-base`.
    for (const control of within(dialog).getAllByRole("button")) expect(control.className).toMatch(/(^| )h-11( |$)/);
    expect(screen.getByLabelText("Name for the new login").className).toMatch(/(^| )text-base( |$)/);

    // Escape in the form closes the form, and then the dialog.
    fireEvent.keyDown(screen.getByLabelText("Name for the new login"), { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();
    expect(screen.queryByLabelText("Name for the new login")).toBeNull();
    fireEvent.click(button("Delete Team login")!);
    const confirm = screen.getByRole("dialog", { name: "Delete Team login?" });
    expect(confirm.parentElement?.parentElement?.className).toContain("[&_button]:min-h-11");
    fireEvent.keyDown(within(confirm).getByRole("button", { name: "Cancel" }), { key: "Escape" });
    expect(onClose).not.toHaveBeenCalled();
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });
});
