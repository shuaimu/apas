import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "@/lib/store";
import { CodexInstancePicker } from "./CodexInstancePicker";
import {
  answerLast, connect, HOST, MACHINE, MINE, sendNoAccess, sendView, sentChanges, SID, SPARE, TEAM, USER, type Raw,
} from "./codexTestHarness";

const onCreate = vi.fn();
const STORED = `apas_codex_instance:${USER}:${MACHINE}`;

function open() {
  return render(<CodexInstancePicker machineId={MACHINE} sessionId={SID} hostname={HOST} onCreate={onCreate} onBack={() => {}} />);
}

const button = (name: string) => screen.queryByRole("button", { name }) as HTMLButtonElement | null;
const choice = (value: string) => document.querySelector<HTMLInputElement>(`input[type="radio"][value="${value}"]`)!;
const chosen = () => document.querySelector<HTMLInputElement>("input[type=radio]:checked")?.value;

const signedInByMe = { state: "signed_in", signed_in_by_me: true, can_sign_in: false, can_sign_out: true };

beforeEach(() => {
  connect();
  onCreate.mockReset();
});

describe("CodexInstancePicker", () => {
  it("offers Default and each login, and creates the tab on the chosen one", () => {
    sendView();
    open();
    const group = screen.getByRole("radiogroup", { name: "Codex login" });
    expect(group.textContent).toContain("Defaultowner@example.com's login on zoo-005");
    expect(group.textContent).toContain("Team loginSigned in by colleague@example.com");
    expect(chosen()).toBe("default");
    fireEvent.click(button("Create tab")!);
    expect(onCreate).toHaveBeenLastCalledWith(undefined);

    fireEvent.click(choice(TEAM));
    fireEvent.click(button("Create tab")!);
    expect(onCreate).toHaveBeenLastCalledWith(TEAM);
    // Nothing but the id is remembered.
    expect({ ...localStorage }).toEqual({ [STORED]: TEAM });
    expect(sessionStorage.length).toBe(0);
  });

  it("preselects the login last used on this machine in this browser", () => {
    localStorage.setItem(STORED, TEAM);
    sendView();
    open();
    expect(chosen()).toBe(TEAM);
  });

  it("does not let a signed-out login be chosen, and selects it once this person has signed in", () => {
    sendView();
    open();
    expect(choice(SPARE).disabled).toBe(true);
    fireEvent.click(button("Sign in to Spare")!);
    fireEvent.click(button("I understand, get a code")!);
    expect(sentChanges()).toMatchObject([{ session_id: SID, action: { type: "sign_in", instance_id: SPARE } }]);
    answerLast();
    expect(chosen()).toBe("default");
    sendView((_, instances) => Object.assign(instances[SPARE], signedInByMe));
    expect(chosen()).toBe(SPARE);
    fireEvent.click(button("Done")!);
    fireEvent.click(button("Create tab")!);
    expect(onCreate).toHaveBeenLastCalledWith(SPARE);
  });

  it("does not select a login that someone else signed in to meanwhile", () => {
    sendView();
    open();
    fireEvent.click(button("Sign in to Spare")!);
    sendView((_, instances) => Object.assign(instances[SPARE], { ...signedInByMe, signed_in_by_me: false, signed_in_by_email: "third@example.com" }));
    expect(chosen()).toBe("default");
  });

  it("never falls back to Default when the chosen login stops being usable", () => {
    sendView();
    open();
    fireEvent.click(choice(TEAM));
    sendView((_, instances) => { instances[TEAM].state = "signed_out"; });
    expect(chosen()).toBeUndefined();
    expect(button("Create tab")!.disabled).toBe(true);
    expect(screen.getByRole("status").textContent).toBe("The chosen login cannot be used now. Choose one.");
    // Nor when it comes back without it.
    sendView((view) => { view.instances = (view.instances as Raw[]).slice(1); });
    expect(button("Create tab")!.disabled).toBe(true);
    fireEvent.click(choice("default"));
    fireEvent.click(button("Create tab")!);
    expect(onCreate).toHaveBeenLastCalledWith(undefined);
  });

  it("keeps a preselected login through a reconnect, or keeps none", () => {
    localStorage.setItem(STORED, TEAM);
    sendView();
    open();
    act(() => useStore.setState({ codexInstances: {} }));
    expect(screen.getByRole("status").textContent).toBe(`${HOST} has not reported its Codex logins yet.`);
    expect(button("Create tab")).toBeNull();
    sendView((_, instances) => { instances[TEAM].state = "signed_out"; });
    expect(chosen()).toBeUndefined();
    sendView();
    expect(chosen()).toBe(TEAM);
  });

  it("offers a login's controls from the flags", () => {
    sendView((_, instances) => { instances[SPARE].can_sign_in = false; });
    open();
    expect(button("Sign in to Spare")).toBeNull();
    expect(button("Add a login")).toBeNull();
    fireEvent.click(button("Continue signing in to Mine")!);
    expect(screen.getByLabelText("Sign-in code").textContent).toBe("WXYZ-12345");
    sendView((view, instances) => {
      view.can_add = true;
      (instances[MINE].signing_in as Raw).mine = false;
    });
    expect(button("Add a login")).not.toBeNull();
    expect(button("Continue signing in to Mine")).toBeNull();
  });

  it("opens the machine's list, with the form when a login is added, for this session", () => {
    sendView((view) => { view.can_add = true; });
    open();
    fireEvent.click(button("Manage logins")!);
    expect(within(screen.getByRole("dialog", { name: `Codex logins on ${HOST}` })).queryByRole("textbox")).toBeNull();
    fireEvent.click(button("Close")!);

    fireEvent.click(button("Add a login")!);
    fireEvent.change(screen.getByLabelText("Name for the new login"), { target: { value: "New" } });
    fireEvent.click(button("Add")!);
    expect(sentChanges()).toMatchObject([{ session_id: SID, action: { type: "add", name: "New" } }]);
  });

  it("creates nothing on a machine that is offline, too old or no longer accessible", () => {
    sendView((view) => { view.online = false; });
    open();
    expect(button("Create tab")).toBeNull();
    expect(screen.getByRole("status").textContent).toContain(`${HOST} is offline.`);
    sendView((view) => { view.supported = false; });
    expect(button("Create tab")).toBeNull();
    expect(screen.getByRole("status").textContent).toContain(`Reboot ${HOST} to update it.`);
    sendNoAccess();
    expect(button("Create tab")).toBeNull();
    expect(document.body.textContent).not.toContain("Team login");
    expect(button("Back")).not.toBeNull();
  });
});
