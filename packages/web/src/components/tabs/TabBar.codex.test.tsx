import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "@/lib/store";
import { buildMachineChoices, type MachineChoice, type MachineChoiceModel } from "@/lib/machineChoice";
import { answerLast, connect, HOST, MACHINE, sendNoAccess, sendView, sentChanges, SID, SPARE, TEAM, USER } from "@/components/codex/codexTestHarness";
import { TabBar } from "./TabBar";

/** The `+` menu's Codex login step, fed with the protocol's golden view. */

const OTHER = "50000000-0000-4000-8000-000000000006";
const onAddTab = vi.fn();

function choicesFor(machines: { id: string; hostname: string; disabledReason?: string }[]): MachineChoiceModel {
  return buildMachineChoices({
    projectId: SID,
    instances: machines.map(({ id, hostname, disabledReason }, index) => ({
      machineId: id, hostname, primary: index === 0, runtimeAccess: !disabledReason,
    })),
    machines: [],
    instancesSupported: true,
    canClone: false,
  });
}
/** One machine runs the project, so the menu shows no Run on step. */
const ONE = choicesFor([{ id: MACHINE, hostname: HOST }]);
const TWO = choicesFor([{ id: MACHINE, hostname: HOST }, { id: OTHER, hostname: "zoo-006" }]);

function bar(machineChoices?: MachineChoiceModel) {
  return (
    <TabBar
      tabs={[]}
      activeTabId={null}
      onSelectTab={vi.fn()}
      onCloseTab={vi.fn()}
      onAddTab={onAddTab}
      onRebootCli={vi.fn()}
      paneStatuses={{}}
      pausedPanes={[]}
      machineChoices={machineChoices}
    />
  );
}

const button = (name: string) => screen.queryByRole("button", { name }) as HTMLButtonElement | null;
// The provider's icon is named too, so an entry's name is "CodexCodex".
const provider = (label: string) => screen.getByRole("button", { name: `${label}${label}` });
const menu = () => screen.queryByLabelText("Add agent choices");
const step = () => screen.queryByRole("region", { name: "Codex login" });
function openMenu(machineChoices: MachineChoiceModel | null = ONE) {
  const view = render(bar(machineChoices ?? undefined));
  fireEvent.click(button("Add agent")!);
  return view;
}
const noInstances = (view: Record<string, unknown>) => { view.instances = []; };

beforeEach(() => {
  Element.prototype.scrollIntoView = vi.fn();
  connect();
  useStore.setState({ sessionId: SID });
  onAddTab.mockReset();
});

describe("choosing Codex where there is no login to choose", () => {
  // Every case here is what the menu did before named logins existed: one
  // click, the same five arguments.
  it.each<[string, () => void, MachineChoiceModel | null]>([
    ["a server that sends no view", () => {}, ONE],
    ["a server without machine choices", () => sendView(), null],
    ["a machine without named logins", () => sendView(noInstances), ONE],
    ["a machine this person may not use", () => sendNoAccess(), ONE],
    ["a machine that is offline", () => sendView((view) => { view.online = false; }), ONE],
    ["a machine with an older APAS", () => sendView((view) => { view.supported = false; }), ONE],
  ])("creates the tab at once: %s", (_, prepare, choices) => {
    prepare();
    openMenu(choices);
    expect(button("Add a Codex login on zoo-005")).toBeNull();
    fireEvent.click(provider("Codex"));
    expect(onAddTab.mock.calls).toEqual([["codex", undefined, undefined, "terminal", undefined]]);
    expect(menu()).toBeNull();
    expect(step()).toBeNull();
  });

  it("creates a tab of any other provider at once on a machine with logins", () => {
    sendView();
    openMenu();
    fireEvent.click(provider("Claude"));
    expect(onAddTab.mock.calls).toEqual([["claude", undefined, undefined, "terminal", undefined]]);
  });

  it("offers the first login on the Codex entry, which itself still creates the tab", () => {
    sendView((view) => { noInstances(view); view.can_add = true; });
    openMenu();
    fireEvent.click(button("Add a Codex login on zoo-005")!);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByRole("textbox")).toBeTruthy();
    expect(onAddTab).not.toHaveBeenCalled();

    // Neither a press nor Escape in the dialog reaches the menu under it.
    fireEvent.mouseDown(within(dialog).getByRole("textbox"));
    expect(menu()).toBeTruthy();
    // The first Escape leaves the form, the second the dialog.
    fireEvent.keyDown(within(dialog).getByRole("textbox"), { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeTruthy();
    fireEvent.keyDown(document.activeElement!, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(menu()).toBeTruthy();

    fireEvent.click(provider("Codex"));
    expect(onAddTab.mock.calls).toEqual([["codex", undefined, undefined, "terminal", undefined]]);
  });

  it("offers it only to someone who may add one, on a machine that runs Codex", () => {
    sendView(noInstances);
    const { rerender } = openMenu();
    expect(button("Add a Codex login on zoo-005")).toBeNull();
    sendView((view) => { noInstances(view); view.can_add = true; });
    expect(button("Add a Codex login on zoo-005")).toBeTruthy();
    const missing: MachineChoice = { ...ONE.choices[0], providers: [{ provider: "codex", installed: false, canInstall: false }] };
    rerender(bar({ ...ONE, choices: [missing], defaultChoice: missing }));
    expect(button("Add a Codex login on zoo-005")).toBeNull();
  });
});

describe("the Codex login step", () => {
  it("creates the tab on the chosen login, naming the machine though Run on is hidden", () => {
    sendView();
    openMenu();
    fireEvent.click(screen.getByLabelText("Isolated git worktree"));
    fireEvent.click(provider("Codex"));
    expect(onAddTab).not.toHaveBeenCalled();
    expect(step()).toBeTruthy();
    expect(menu()!.textContent).toContain("New Codex tab on zoo-005");
    expect(document.activeElement).toBe(menu());

    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    fireEvent.click(button("Create tab")!);
    expect(onAddTab.mock.calls).toEqual([
      ["codex", undefined, true, "terminal", expect.objectContaining({ machineId: MACHINE }), TEAM],
    ]);
    expect(menu()).toBeNull();
    expect(localStorage.getItem(`apas_codex_instance:${USER}:${MACHINE}`)).toBe(TEAM);
  });

  it("creates a tab on Default when that is the choice, and goes back to the providers", () => {
    sendView();
    openMenu();
    fireEvent.click(provider("Codex"));
    fireEvent.click(button("Back")!);
    expect(step()).toBeNull();
    fireEvent.click(provider("Codex"));
    fireEvent.click(button("Create tab")!);
    expect(onAddTab.mock.calls).toEqual([
      ["codex", undefined, undefined, "terminal", expect.objectContaining({ machineId: MACHINE }), undefined],
    ]);
  });

  it("asks only on the machine that has logins", () => {
    sendView();
    openMenu(TWO);
    fireEvent.click(screen.getByRole("radio", { name: /^zoo-006/ }));
    fireEvent.click(provider("Codex"));
    expect(onAddTab.mock.calls).toEqual([
      ["codex", undefined, undefined, "terminal", expect.objectContaining({ machineId: OTHER })],
    ]);

    fireEvent.click(button("Add agent")!);
    fireEvent.click(provider("Codex"));
    expect(step()).toBeTruthy();
    // Opening the menu anew starts from the providers.
    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.click(button("Add agent")!);
    expect(step()).toBeNull();
  });

  it("stays open while the list is gone after a lost connection, and keeps the choice", () => {
    sendView();
    openMenu();
    fireEvent.click(provider("Codex"));
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    act(() => useStore.setState({ codexInstances: {} }));
    expect(step()).toBeTruthy();
    expect(button("Create tab")).toBeNull();
    sendView();
    expect((screen.getByRole("radio", { name: /^Team login/ }) as HTMLInputElement).checked).toBe(true);
  });

  it("does not move the tab to another machine when this one can no longer take it", () => {
    sendView();
    const { rerender } = openMenu(TWO);
    fireEvent.click(provider("Codex"));
    fireEvent.click(screen.getByRole("radio", { name: /^Team login/ }));
    rerender(bar(choicesFor([{ id: OTHER, hostname: "zoo-006" }])));
    fireEvent.click(button("Create tab")!);
    expect(onAddTab).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toContain("zoo-005 cannot take a new tab now.");
    fireEvent.click(button("Back")!);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("signs in from the step, in a dialog whose keys and presses stay out of the menu", () => {
    sendView();
    openMenu();
    fireEvent.click(provider("Codex"));
    fireEvent.click(button("Sign in to Spare")!);
    const dialog = screen.getByRole("dialog");
    fireEvent.mouseDown(dialog);
    fireEvent.click(button("I understand, get a code")!);
    expect(sentChanges()).toMatchObject([{ session_id: SID, machine_id: MACHINE, action: { type: "sign_in", instance_id: SPARE } }]);
    answerLast();
    fireEvent.keyDown(dialog, { key: "Escape" });
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(step()).toBeTruthy();
  });
});
