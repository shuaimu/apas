import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { useStore, type MachineWithProjects, type SessionInfo } from "@/lib/store";
import { readSelectedPane } from "@/lib/mobileSelectedPane";
import { MobileCodeHome, type MobileCodeHomeProps } from "./MobileCodeHome";

function session(overrides: Partial<SessionInfo> & Pick<SessionInfo, "id">): SessionInfo {
  return {
    status: "active",
    isActive: true,
    ...overrides,
  };
}

/// The home fetches one bootstrap document; machines ride along in it.
function stubBootstrap(body: Record<string, unknown>) {
  vi.stubGlobal("fetch", vi.fn().mockResolvedValue({
    ok: true,
    json: async () => body,
  }));
}

function renderHomeWith(overrides: Partial<MobileCodeHomeProps> = {}) {
  const props: MobileCodeHomeProps = {
    active: false,
    connected: true,
    machineListReceived: false,
    legacySessions: [],
    token: "token",
    onAccount: vi.fn(),
    onManageMachines: vi.fn(),
    onOpenSession: vi.fn(),
    onRebootDaemon: vi.fn(),
    onRefreshMachines: vi.fn(),
    ...overrides,
  };
  const view = render(<MobileCodeHome {...props} />);
  return {
    props,
    rerender: (next: MobileCodeHomeProps) => view.rerender(<MobileCodeHome {...next} />),
  };
}

function renderHome(overrides: Partial<MobileCodeHomeProps> = {}) {
  const props: MobileCodeHomeProps = {
    active: false,
    connected: true,
    machineListReceived: false,
    legacySessions: [
      session({ id: "session-a", workingDir: "/workspace/alpha", hostname: "builder-a" }),
      session({ id: "session-b", workingDir: "/workspace/beta", hostname: "builder-b", status: "completed", isActive: false }),
    ],
    token: "token",
    onAccount: vi.fn(),
    onManageMachines: vi.fn(),
    onOpenSession: vi.fn(),
    onRebootDaemon: vi.fn(),
    ...overrides,
  };
  render(<MobileCodeHome {...props} />);
  return props;
}

afterEach(() => {
  cleanup();
  window.localStorage.removeItem("apas_mobile_cluster_owner");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("MobileCodeHome", () => {
  it("renders project, idle, and machine categories", () => {
    renderHome();

    expect(screen.getByRole("heading", { name: "Coding sessions" })).toBeTruthy();
    const options = screen.getByRole("button", { name: "More options" });
    expect(options.getAttribute("aria-expanded")).toBe("false");
    expect(screen.queryByRole("menu", { name: "Session options" })).toBeNull();
    fireEvent.click(options);
    expect(options.getAttribute("aria-expanded")).toBe("true");
    expect(screen.getByRole("menuitem", { name: "Account" })).toBeTruthy();
    expect(screen.getByRole("menuitem", { name: "New task" })).toBeTruthy();
    fireEvent.keyDown(document, { key: "Escape" });
    expect(screen.queryByRole("menu", { name: "Session options" })).toBeNull();
    expect(options.getAttribute("aria-expanded")).toBe("false");
    expect(document.activeElement).toBe(options);
    expect(screen.getByRole("button", { name: "All projects" }).getAttribute("aria-pressed")).toBe("true");
    expect(screen.getByRole("button", { name: "Idle sessions" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Usage limited" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Active" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Attention" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Completed" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Recent" })).toBeNull();
    expect(screen.getByRole("button", { name: "Open alpha" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open beta" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Idle sessions" }));
    // The idle view lists agents, not projects. These legacy sessions carry no
    // pane detail, so it reports nothing rather than listing them wholesale.
    expect(screen.getByText("No idle sessions")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Open alpha" })).toBeNull();
  });

  it("reports a controlled list selection to the mounted mobile shell", () => {
    const onSelectedViewChange = vi.fn();
    const home = renderHomeWith({ selectedView: "all", onSelectedViewChange });

    fireEvent.click(screen.getByRole("button", { name: "Idle sessions" }));
    expect(onSelectedViewChange).toHaveBeenCalledWith("idle");

    home.rerender({ ...home.props, selectedView: "idle" });
    expect(screen.getByRole("button", { name: "Idle sessions" }).getAttribute("aria-pressed")).toBe("true");
  });

  it("badges a running project by what its agents do and one that runs nowhere by its state", () => {
    renderHome({
      legacySessions: [
        session({ id: "working", workingDir: "/workspace/working", isWorking: true }),
        session({ id: "idle", workingDir: "/workspace/idle", isWorking: false }),
        // Nobody has recorded a state: shown from what runs, so closed.
        session({ id: "unrecorded", workingDir: "/workspace/unrecorded", isActive: false, isWorking: false }),
        session({ id: "closed", workingDir: "/workspace/closed", isActive: false, isWorking: false, openState: "closed" }),
        // Recorded open, and no machine runs it.
        session({ id: "away", workingDir: "/workspace/away", isActive: false, isWorking: false, openState: "open" }),
        // Closed, but a machine still runs it: its agents are as they are.
        session({ id: "lingering", workingDir: "/workspace/lingering", isWorking: true, openState: "closed" }),
      ],
    });

    const badge = (name: string, text: string) => within(screen.getByRole("button", { name: `Open ${name}` })).getByText(text);
    expect(badge("working", "Working")).toBeTruthy();
    expect(badge("idle", "Idle")).toBeTruthy();
    expect(badge("unrecorded", "Closed").className).not.toContain("bg-red-100");
    expect(badge("closed", "Closed").className).not.toContain("bg-red-100");
    expect(badge("away", "Not running").className).toContain("bg-red-100");
    expect(badge("lingering", "Working")).toBeTruthy();
    expect(screen.queryByText("Offline")).toBeNull();
    for (const name of ["working", "idle", "unrecorded", "closed", "away", "lingering"]) {
      expect(within(screen.getByRole("button", { name: `Open ${name}` })).queryByText("Active")).toBeNull();
    }
  });

  it("takes a project's state from the bootstrap until the live list arrives, then from the live list", async () => {
    stubBootstrap({
      sessions: [{
        id: "session-a",
        project_id: "project-a",
        project_name: "alpha",
        hostname: "builder-a",
        is_active: false,
        open_state: "open",
      }],
      machines: [],
    });
    const home = renderHomeWith({ active: true, legacySessions: [] });
    const card = await screen.findByRole("button", { name: "Open alpha" });
    expect(within(card).getByText("Not running")).toBeTruthy();

    // The live list is the authority, also when it says nobody has recorded
    // a state.
    home.rerender({
      ...home.props,
      legacySessions: [session({ id: "session-a", projectId: "project-a", workingDir: "/workspace/alpha", isActive: false })],
    });
    expect(within(screen.getByRole("button", { name: "Open alpha" })).getByText("Closed")).toBeTruthy();
  });

  it("excludes agents in projects that are not running", async () => {
    // Replaces the old project-level rule. A stopped project's panes report
    // "not working" because nothing is running at all, which is not the same as
    // an agent waiting for you.
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        sessions: [
          {
            id: "session-a",
            project_name: "alpha",
            status: "active",
            is_active: true,
            is_working: true,
            panes: [{ pane_id: 1, label: "Working one", kind: "terminal", provider: "codex", is_working: true }],
          },
          {
            id: "session-b",
            project_name: "beta",
            status: "active",
            is_active: true,
            is_working: false,
            panes: [{ pane_id: 2, label: "Waiting one", kind: "terminal", provider: "claude", is_working: false }],
          },
          {
            id: "session-c",
            project_name: "gamma",
            status: "ended",
            is_active: false,
            is_working: false,
            panes: [{ pane_id: 3, label: "Stopped one", kind: "terminal", provider: "claude", is_working: false }],
          },
        ],
      }),
    }));
    renderHome({ active: true, legacySessions: [] });

    fireEvent.click(screen.getByRole("button", { name: "Idle sessions" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Open Waiting one in beta" })).toBeTruthy();
    });
    expect(screen.queryByRole("button", { name: /Working one/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Stopped one/ })).toBeNull();
  });

  it("does not preserve a stale bootstrap working flag once live inventory is present", async () => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        sessions: [{
          id: "session-a",
          project_name: "alpha",
          status: "active",
          is_active: true,
          is_working: true,
        }],
      }),
    }));
    renderHome({
      active: true,
      legacySessions: [session({ id: "session-a", workingDir: "/workspace/alpha", isWorking: undefined })],
    });

    await waitFor(() => {
      expect(within(screen.getByRole("button", { name: "Open alpha" })).getByText("Idle")).toBeTruthy();
    });
  });

  it("shows the most recently messaged session first", async () => {
    vi.stubGlobal("fetch", vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        sessions: [
          {
            id: "session-a",
            project_name: "alpha",
            status: "active",
            is_active: true,
            last_user_input_at: "2026-08-08T12:00:00Z",
          },
          {
            id: "session-b",
            project_name: "beta",
            status: "active",
            is_active: true,
            last_user_input_at: "2026-08-09T12:00:00Z",
          },
        ],
      }),
    }));
    renderHome({ active: true, legacySessions: [] });

    await waitFor(() => {
      const cards = screen.getAllByRole("button")
        .map((button) => button.getAttribute("aria-label"))
        .filter((label): label is string => Boolean(label?.startsWith("Open ")));
      expect(cards).toEqual(["Open beta", "Open alpha"]);
    });
  });

  it("opens cards and maps New task to an honest running-project chooser", () => {
    const props = renderHome();

    fireEvent.click(screen.getByRole("button", { name: "More options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "New task" }));
    const dialog = screen.getByRole("dialog", { name: "Start coding work" });
    expect(dialog).toBeTruthy();
    expect(screen.getByText(/use its \+ control/)).toBeTruthy();
    const chooser = within(dialog);
    expect(chooser.getByRole("button", { name: /alpha/ })).toBeTruthy();
    expect(chooser.queryByRole("button", { name: /beta/ })).toBeNull();

    fireEvent.click(chooser.getByRole("button", { name: /alpha/ }));
    expect(props.onOpenSession).toHaveBeenCalledWith("session-a", "alpha");
  });

  it("lists machines in place of the sessions when Machines is selected", async () => {
    // The bootstrap already carries machines; the list must not cost a
    // second request.
    stubBootstrap({
      sessions: [],
      machines: [
        {
          machine: {
            machine_id: "machine-1",
            hostname: "zoo-005",
            os: "linux",
            arch: "x86_64",
            last_seen: new Date().toISOString(),
          },
          projects: [{ project_id: "p1", is_running: true }, { project_id: "p2" }],
        },
      ],
    });
    renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText("zoo-005")).toBeTruthy();
    expect(screen.getByText(/linux\/x86_64/)).toBeTruthy();
    expect(screen.getByText(/1 project running/)).toBeTruthy();
    expect(screen.getByText("Connected")).toBeTruthy();
  });

  it("lists each machine's installed providers, from the bootstrap and from the live list", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        {
          machine: {
            machine_id: "machine-mac",
            hostname: "Shuais-MacBook-Air-2.local",
            providers: [
              { provider: "claude", installed: true, version: "2.1.233", can_install: false },
              { provider: "omp", installed: false, can_install: true },
            ],
          },
          projects: [],
        },
        // An older daemon reports nothing: no line at all.
        { machine: { machine_id: "machine-old", hostname: "zoo-005" }, projects: [] },
      ],
    });
    const { props, rerender } = renderHomeWith({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    const line = await screen.findByText("Providers: Claude");
    expect(line.getAttribute("title")).toBe("Claude 2.1.233");
    expect(screen.getAllByText(/^Providers:/)).toHaveLength(1);

    const live: MachineWithProjects[] = [{
      machine: {
        machineId: "machine-mac",
        hostname: "Shuais-MacBook-Air-2.local",
        os: "macos",
        arch: "aarch64",
        providers: [
          { provider: "claude", installed: true, version: "2.1.233", canInstall: false },
          { provider: "omp", installed: true, version: "18.20.0", canInstall: true },
        ],
      },
      projects: [],
    }];
    rerender({ ...props, machineListReceived: true, liveMachines: live });
    expect((await screen.findByText("Providers: Claude, OMP")).getAttribute("title")).toBe("Claude 2.1.233, OMP 18.20.0");
  });

  it("reports a machine whose daemon has gone quiet as offline", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        {
          machine: {
            machine_id: "machine-1",
            hostname: "zoo-002",
            last_seen: new Date(Date.now() - 10 * 60_000).toISOString(),
          },
          projects: [],
        },
      ],
    });
    renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText("Offline")).toBeTruthy();
    expect(screen.getByText(/0 projects running/)).toBeTruthy();
  });

  it("reboots the daemon of the machine whose control was tapped, after confirming", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005" }, projects: [] },
        { machine: { machine_id: "machine-b", hostname: "zoo-006" }, projects: [] },
      ],
    });
    const props = renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    fireEvent.click(await screen.findByRole("button", { name: "Reboot the daemon on zoo-006" }));
    expect(props.onRebootDaemon).not.toHaveBeenCalled();

    const dialog = screen.getByRole("dialog", { name: /Reboot the daemon on zoo-006/ });
    // The dialog must say what the reboot does: projects run inside the
    // daemon, so they restart; terminal agents are in separate hosts.
    expect(within(dialog).getByText(/Every project running on zoo-006 restarts with it\. Terminal agents normally keep running/)).toBeTruthy();
    expect(within(dialog).queryByText(/does not own/)).toBeNull();
    fireEvent.click(within(dialog).getByRole("button", { name: "Reboot" }));

    expect(props.onRebootDaemon).toHaveBeenCalledWith("machine-b", "zoo-006");
  });

  it("lists idle agents one per pane, including inside a working project", async () => {
    // The case the project-level view could not express: this project reads as
    // working, so every idle pane in it used to be invisible.
    stubBootstrap({
      sessions: [
        {
          id: "session-a",
          project_name: "mako",
          hostname: "zoo-005",
          status: "active",
          is_active: true,
          is_working: true,
          panes: [
            { pane_id: 3, label: "Claude terminal 3", kind: "terminal", provider: "claude", is_working: false },
            { pane_id: 4, label: "Codex terminal 2", kind: "terminal", provider: "codex", is_working: true },
          ],
        },
      ],
      machines: [],
    });
    renderHome({ active: true, legacySessions: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    expect(await screen.findByRole("button", { name: "Open Claude terminal 3 in mako" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Codex terminal 2/ })).toBeNull();
    const row = screen.getByRole("button", { name: "Open Claude terminal 3 in mako" });
    const text = row.textContent ?? "";
    expect(text).toContain("zoo-005");
    // Project before agent: the project places the row, the agent is what you
    // are opening, and both are named on the prominent line.
    expect(text.indexOf("mako")).toBeGreaterThanOrEqual(0);
    expect(text.indexOf("mako")).toBeLessThan(text.indexOf("Claude terminal 3"));
  });

  it("ranks the most recently idle agent first and leaves legacy panes last", async () => {
    stubBootstrap({
      sessions: [
        {
          id: "session-old",
          project_name: "older",
          status: "active",
          is_active: true,
          panes: [{
            pane_id: 1,
            label: "Older agent",
            kind: "terminal",
            provider: "claude",
            is_working: false,
            idle_since: "2026-08-20T12:00:00Z",
          }],
        },
        {
          id: "session-legacy",
          project_name: "legacy",
          status: "active",
          is_active: true,
          panes: [{
            pane_id: 2,
            label: "Legacy agent",
            kind: "terminal",
            provider: "claude",
            is_working: false,
          }],
        },
        {
          id: "session-new",
          project_name: "newer",
          status: "active",
          is_active: true,
          panes: [{
            pane_id: 3,
            label: "Newest agent",
            kind: "terminal",
            provider: "codex",
            is_working: false,
            idle_since: "2026-08-20T13:00:00Z",
          }],
        },
      ],
      machines: [],
    });
    renderHome({ active: true, legacySessions: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    await screen.findByRole("button", { name: "Open Newest agent in newer" });

    const rows = screen.getAllByRole("button")
      .map((button) => button.getAttribute("aria-label"))
      .filter((label): label is string => Boolean(label?.startsWith("Open ")));
    expect(rows).toEqual([
      "Open Newest agent in newer",
      "Open Older agent in older",
      "Open Legacy agent in legacy",
    ]);
  });

  it("limits a tab on a named Codex login by that login, not by the machine's own", async () => {
    const machineId = "50000000-0000-4000-8000-000000000002";
    const limited = { sevenDay: { utilization: 1 }, usageLimited: { window: "weekly" as const, resetsAt: "2099-08-23T13:00:00Z" } };
    stubBootstrap({
      sessions: [{
        id: "session-a", cli_client_id: "cli-a", project_name: "mako", hostname: "zoo-005", status: "active", is_active: true,
        panes: [
          { pane_id: 1, label: "On Default", kind: "terminal", provider: "codex", is_working: false, machine_id: machineId },
          { pane_id: 2, label: "On Team login", kind: "terminal", provider: "codex", is_working: false, machine_id: machineId, codex_instance: "0a1b2c3d4e5f" },
          // The server says so itself, as in the protocol's
          // server-sessions-codex-instance.json: enough before any view came.
          { pane_id: 3, label: "On Spare", kind: "terminal", provider: "codex", is_working: false, machine_id: machineId, codex_instance: "1b2c3d4e5f6a", usage_limited: { window: "weekly", resets_at: "2099-01-03T09:00:00Z" } },
        ],
      }],
      machines: [],
    });
    renderHome({ active: true, legacySessions: [], usageLimits: new Map([["cli-a", { codex: limited }]]) });
    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    const row = async (label: string) => (await screen.findByRole("button", { name: `Open ${label} in mako` })).textContent;
    expect(await row("On Default")).toContain("Weekly usage limited");
    expect(await row("On Team login")).not.toContain("usage limited");
    expect(await row("On Spare")).toContain("Weekly usage limited");

    // Its own login runs out: that comes with the machine's view.
    try {
      act(() => useStore.setState({
        codexInstances: {
          [machineId]: {
            accessible: true, online: true, supported: true, isOwner: true, canAdd: true, revision: 1,
            instances: [{
              instanceId: "0a1b2c3d4e5f", name: "Team login", state: "signed_in", signedInByMe: true, runningTabs: 1, limits: limited,
              canSignIn: false, canCancel: false, canSignOut: true, canRename: true, canDelete: true,
            }],
          },
        },
      }));
      expect(await row("On Team login")).toContain("Weekly usage limited");
    } finally {
      act(() => useStore.setState({ codexInstances: {} }));
    }
  });

  it("puts a provider-blocked pane below idle panes and shows its reset status", async () => {
    stubBootstrap({
      sessions: [
        {
          id: "session-a",
          cli_client_id: "cli-a",
          project_name: "mako",
          hostname: "zoo-005",
          status: "active",
          is_active: true,
          panes: [
            { pane_id: 197, label: "Claude 4", kind: "terminal", provider: "claude", is_working: false },
            { pane_id: 198, label: "Codex 4", kind: "terminal", provider: "codex", is_working: false },
          ],
        },
      ],
      machines: [],
    });
    renderHome({
      active: true,
      legacySessions: [],
      usageLimits: new Map([
        ["cli-a", {
          claude: {
            sevenDay: { utilization: 1 },
            usageLimited: { window: "weekly", resetsAt: "2099-08-23T13:00:00Z" },
          },
        }],
      ]),
    });

    const projectRow = await screen.findByRole("button", { name: "Open mako" });
    expect(projectRow.textContent).toContain("Idle");

    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    expect(screen.queryByRole("button", { name: "Usage limited" })).toBeNull();
    expect(screen.getByRole("heading", { name: "Usage limited" })).toBeTruthy();
    const idleRow = await screen.findByRole("button", { name: "Open Codex 4 in mako" });
    const limitedRow = await screen.findByRole("button", { name: "Open Claude 4 in mako" });
    expect(limitedRow.textContent).toContain("Weekly usage limited");
    expect(limitedRow.textContent).toContain("Resets in");
    expect(idleRow.compareDocumentPosition(limitedRow) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("shows pending answers ahead of idle and usage-limited panes", async () => {
    stubBootstrap({
      sessions: [{
        id: "session-a",
        cli_client_id: "cli-a",
        project_name: "mako-cloud",
        hostname: "zoo-005",
        status: "active",
        is_active: true,
        is_working: false,
        attention_count: 1,
        panes: [
          { pane_id: 305, label: "Claude 3", kind: "terminal", provider: "claude", is_working: false, awaiting_answer: true },
          { pane_id: 306, label: "Idle helper", kind: "terminal", provider: "codex", is_working: false },
          { pane_id: 307, label: "Limited helper", kind: "terminal", provider: "claude", is_working: false },
        ],
      }],
      machines: [],
    });
    renderHome({
      active: true,
      legacySessions: [],
      usageLimits: new Map([["cli-a", {
        claude: {
          sevenDay: { utilization: 1 },
          usageLimited: { window: "weekly", resetsAt: "2099-08-23T13:00:00Z" },
        },
      }]]),
    });

    const projectRow = await screen.findByRole("button", { name: "Open mako-cloud" });
    expect(projectRow.textContent).toContain("Pending answer");
    expect(projectRow.textContent).not.toContain("Working");

    fireEvent.click(screen.getByRole("button", { name: "Idle sessions" }));
    const pending = screen.getByRole("button", { name: "Open Claude 3 in mako-cloud" });
    const idle = screen.getByRole("button", { name: "Open Idle helper in mako-cloud" });
    const limited = screen.getByRole("button", { name: "Open Limited helper in mako-cloud" });
    expect(pending.textContent).toContain("Pending answer");
    expect(pending.compareDocumentPosition(idle) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(idle.compareDocumentPosition(limited) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("remembers the tapped agent so the session opens on it", async () => {
    stubBootstrap({
      sessions: [
        {
          id: "session-a",
          project_name: "mako",
          status: "active",
          is_active: true,
          panes: [
            { pane_id: 7, label: "Claude terminal 3", kind: "terminal", provider: "claude", is_working: false },
          ],
        },
      ],
      machines: [],
    });
    const props = renderHome({ active: true, legacySessions: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    fireEvent.click(await screen.findByRole("button", { name: "Open Claude terminal 3 in mako" }));

    expect(readSelectedPane("session-a")).toBe(7);
    expect(props.onOpenSession).toHaveBeenCalledWith("session-a", "mako");
  });

  it("treats a session with no pane detail as unknown rather than idle", async () => {
    // An older server omits the field entirely; filling the list with every
    // session would be worse than showing nothing.
    stubBootstrap({
      sessions: [{ id: "session-a", project_name: "mako", status: "active", is_active: true }],
      machines: [],
    });
    renderHome({ active: true, legacySessions: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    expect(await screen.findByText("No idle sessions")).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Open .* in mako/ })).toBeNull();
  });

  it("says so when every agent is working", async () => {
    stubBootstrap({
      sessions: [
        {
          id: "session-a",
          project_name: "mako",
          status: "active",
          is_active: true,
          is_working: true,
          panes: [{ pane_id: 3, label: "Busy", kind: "terminal", provider: "codex", is_working: true }],
        },
      ],
      machines: [],
    });
    renderHome({ active: true, legacySessions: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Idle sessions" }));
    expect(await screen.findByText("No idle sessions")).toBeTruthy();
    expect(screen.getByText(/currently working/)).toBeTruthy();
  });

  it("offers to update the machines that are behind, and only those", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005", daemon_version: "26.08.74" }, projects: [] },
        { machine: { machine_id: "machine-b", hostname: "zoo-006", daemon_version: "26.08.70" }, projects: [] },
      ],
    });
    renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    // zoo-006 is behind a machine it can see; zoo-005 is the newest thing there is.
    expect(await screen.findByRole("button", { name: "Reboot and update the daemon on zoo-006" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reboot the daemon on zoo-005" })).toBeTruthy();
    expect(screen.getByText("Reboot to update")).toBeTruthy();
  });

  it("recognises a fleet that is uniformly behind the server", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005", daemon_version: "26.08.74" }, projects: [] },
        { machine: { machine_id: "machine-b", hostname: "zoo-006", daemon_version: "26.08.74" }, projects: [] },
      ],
    });
    // Nothing the machines report is newer than each other, so without the
    // server's version every one of them would read as current.
    renderHome({ active: true, serverVersion: "26.09.3" });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByRole("button", { name: "Reboot and update the daemon on zoo-005" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reboot and update the daemon on zoo-006" })).toBeTruthy();
  });

  it("shows each machine's version, and says so when there is none", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005", daemon_version: "26.08.74" }, projects: [] },
        { machine: { machine_id: "machine-b", hostname: "zoo-006" }, projects: [] },
      ],
    });
    renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText(/26\.08\.74/)).toBeTruthy();
    expect(screen.getByText(/version unknown/)).toBeTruthy();
    // An unreadable version is not evidence of being behind.
    expect(screen.getByRole("button", { name: "Reboot the daemon on zoo-006" })).toBeTruthy();
  });

  it("sends the same request from either wording", async () => {
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005", daemon_version: "26.08.74" }, projects: [] },
        { machine: { machine_id: "machine-b", hostname: "zoo-006", daemon_version: "26.08.70" }, projects: [] },
      ],
    });
    const props = renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    fireEvent.click(await screen.findByRole("button", { name: "Reboot and update the daemon on zoo-006" }));
    const dialog = screen.getByRole("dialog", { name: /Reboot and update the daemon on zoo-006/ });
    expect(within(dialog).getByText(/behind/)).toBeTruthy();
    expect(within(dialog).getByText(/Every project running on zoo-006 restarts with it/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Reboot to update" }));

    expect(props.onRebootDaemon).toHaveBeenCalledWith("machine-b", "zoo-006");
  });

  it("shows the pushed machine list rather than the bootstrap snapshot", async () => {
    // The bug: bootstrap is fetched once, so a daemon restarted onto a new
    // version kept reading as the old one until the page was reloaded by hand.
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005", daemon_version: "26.08.74" }, projects: [] },
      ],
    });
    const { rerender, props } = renderHomeWith({
      active: true,
      machineListReceived: true,
      liveMachines: [
        {
          machine: { machineId: "machine-a", hostname: "zoo-005", os: "linux", arch: "x64", daemonVersion: "26.08.74" },
          projects: [],
        },
      ],
    });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText(/26\.08\.74/)).toBeTruthy();

    // The daemon comes back on a new version; the server pushes it.
    rerender({
      ...props,
      liveMachines: [
        {
          machine: { machineId: "machine-a", hostname: "zoo-005", os: "linux", arch: "x64", daemonVersion: "26.08.78" },
          projects: [],
        },
      ],
    });

    expect(await screen.findByText(/26\.08\.78/)).toBeTruthy();
    expect(screen.queryByText(/26\.08\.74/)).toBeNull();
  });

  it("falls back to the bootstrap snapshot until a list has been pushed", async () => {
    // A cold open is a heartbeat away from the first push, and an empty list
    // reads as "no machines" rather than "not yet".
    stubBootstrap({
      sessions: [],
      machines: [
        { machine: { machine_id: "machine-a", hostname: "zoo-005", daemon_version: "26.08.74" }, projects: [] },
      ],
    });
    renderHomeWith({ active: true, liveMachines: [] });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText("zoo-005")).toBeTruthy();
    expect(screen.queryByText(/No machines yet/)).toBeNull();
  });

  it("asks for a machine list when the machines tab is opened", async () => {
    stubBootstrap({ sessions: [], machines: [] });
    const { props } = renderHomeWith({ active: true });

    expect(props.onRefreshMachines).not.toHaveBeenCalled();
    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(props.onRefreshMachines).toHaveBeenCalled();
  });

  it("sends nothing when a daemon reboot is dismissed", async () => {
    stubBootstrap({
      sessions: [],
      machines: [{ machine: { machine_id: "machine-a", hostname: "zoo-005" }, projects: [] }],
    });
    const props = renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    fireEvent.click(await screen.findByRole("button", { name: "Reboot the daemon on zoo-005" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(props.onRebootDaemon).not.toHaveBeenCalled();
  });

  it("says so plainly when the account can reach no machines", async () => {
    stubBootstrap({ sessions: [], machines: [] });
    renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText("No machines yet")).toBeTruthy();
  });

  it("labels shared compute and never exposes its owner-only reboot control", async () => {
    stubBootstrap({
      sessions: [],
      machines: [{
        machine: { machine_id: "shared-machine", hostname: "owner-host", last_seen: new Date().toISOString() },
        projects: [],
        cluster_owner_user_id: "owner-id",
        cluster_access: "member",
        shared_provisioning_available: true,
      }],
    });
    renderHome({ active: true });

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect(await screen.findByText(/Shared projects run on the owner/)).toBeTruthy();
    expect(screen.queryByRole("button", { name: /Reboot the daemon on owner-host/ })).toBeNull();
  });

  it("retains the selected shared cluster after mobile navigation remounts the home", async () => {
    const bootstrap = {
      sessions: [],
      machines: [
        {
          machine: { machine_id: "owned-machine", hostname: "mine", last_seen: new Date().toISOString() },
          projects: [],
          cluster_access: "owner",
        },
        {
          machine: { machine_id: "shared-machine", hostname: "shared", last_seen: new Date().toISOString() },
          projects: [],
          cluster_owner_user_id: "owner-id",
          cluster_access: "member",
          shared_provisioning_available: true,
        },
      ],
    };
    stubBootstrap(bootstrap);
    const props: MobileCodeHomeProps = {
      active: true,
      connected: true,
      machineListReceived: false,
      legacySessions: [],
      token: "token",
      onAccount: vi.fn(),
      onManageMachines: vi.fn(),
      onOpenSession: vi.fn(),
      onRebootDaemon: vi.fn(),
    };
    const first = render(<MobileCodeHome {...props} />);

    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    fireEvent.change(screen.getByLabelText("Mobile selected cluster"), { target: { value: "owner-id" } });
    expect(await screen.findByText("shared")).toBeTruthy();
    first.unmount();

    render(<MobileCodeHome {...props} />);
    fireEvent.click(await screen.findByRole("button", { name: "Machines" }));
    expect((screen.getByLabelText("Mobile selected cluster") as HTMLSelectElement).value).toBe("owner-id");
    expect(await screen.findByText("shared")).toBeTruthy();
    expect(screen.queryByText("mine")).toBeNull();
  });

  it("keeps Account and machine management reachable without permanent bars", () => {
    const props = renderHome({ legacySessions: [] });

    fireEvent.click(screen.getByRole("button", { name: "More options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Account" }));
    expect(props.onAccount).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Start a task" }));
    // Opening is the project's own control and the Machines page's; nothing
    // is "started from Machines" any more.
    expect(screen.getByText("No project is running. Open one from its project screen or from Machines first.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Manage machines and projects" }));
    expect(props.onManageMachines).toHaveBeenCalledTimes(1);
  });
});

describe("mobile registered projects", () => {
  const registeredProject = {
    projectId: "project-q-index",
    name: "q-index",
    path: "/workspace/q-index",
    isRunning: false,
  };
  const inventory: MachineWithProjects = {
    machine: { machineId: "machine-q", hostname: "builder-q", os: "linux", arch: "x64" },
    projects: [registeredProject],
    clusterOwnerUserId: "owner-q",
    clusterAccess: "owner",
  };
  const bootstrapInventory = {
    machine: { machine_id: "machine-q", hostname: "builder-q" },
    projects: [{
      project_id: registeredProject.projectId,
      name: registeredProject.name,
      path: registeredProject.path,
      is_running: false,
    }],
    cluster_owner_user_id: "owner-q",
    cluster_access: "owner",
  };

  it("shows a bootstrap registration with owner-scoped navigation, not a session action", async () => {
    stubBootstrap({ sessions: [], machines: [bootstrapInventory] });
    const home = renderHomeWith({ active: true, liveMachines: [] });
    const card = await screen.findByRole("article", { name: "Registered project q-index" });
    expect(within(card).getByText("/workspace/q-index")).toBeTruthy();
    expect(within(card).getByText("builder-q")).toBeTruthy();
    // Registered and closed.
    expect(within(card).getByText("Closed")).toBeTruthy();
    expect(within(card).queryByText("Stopped")).toBeNull();
    expect(within(card).queryByText("No recent activity")).toBeNull();
    expect(within(card).queryByRole("button")).toBeNull();
    const link = within(card).getByRole("link", { name: "View q-index on Machines" });
    const target = new URL(link.getAttribute("href")!, "https://apas.test");
    expect(target.pathname).toBe("/machines");
    expect(Object.fromEntries(target.searchParams)).toEqual({
      cluster_owner: "owner-q", machine: "machine-q", project: "project-q-index",
    });
    link.focus();
    expect(document.activeElement).toBe(link);
    // Leave navigation to the browser, without allowing jsdom to leave the test.
    link.addEventListener("click", (event) => event.preventDefault(), { once: true });
    fireEvent.click(link);
    expect(home.props.onOpenSession).not.toHaveBeenCalled();
    expect(home.props.onRebootDaemon).not.toHaveBeenCalled();
    expect(fetch).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "Idle sessions" }));
    expect(screen.queryByRole("article", { name: "Registered project q-index" })).toBeNull();
    expect(screen.getByText("No idle sessions")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "All projects" }));
    expect(screen.getByRole("article", { name: "Registered project q-index" })).toBeTruthy();
  });

  it("reads a registration's recorded state from the bootstrap's machine entry", async () => {
    // Recorded open while its machine does not run it.
    stubBootstrap({
      sessions: [],
      machines: [{ ...bootstrapInventory, projects: [{ ...bootstrapInventory.projects[0], open_state: "open" }] }],
    });
    renderHomeWith({ active: true, liveMachines: [] });
    const card = await screen.findByRole("article", { name: "Registered project q-index" });
    expect(within(card).getByText("Open")).toBeTruthy();
    expect(within(card).queryByText("Closed")).toBeNull();
  });

  it("keeps the preferred stopped host from bootstrap through reordered live heartbeats", async () => {
    const bootstrapMachines = ["002", "005"].map((suffix) => ({
      ...bootstrapInventory,
      machine: { machine_id: `machine-${suffix}`, hostname: `zoo-${suffix}` },
      projects: [{ ...bootstrapInventory.projects[0], preferred_machine_id: "machine-005" }],
    }));
    stubBootstrap({ sessions: [], machines: bootstrapMachines });
    const home = renderHomeWith({ active: true });
    await screen.findByRole("article", { name: "Registered project q-index" });
    const expectPreferredCard = () => {
      const cards = screen.getAllByRole("article", { name: "Registered project q-index" });
      expect(cards).toHaveLength(1);
      const card = cards[0];
      expect(within(card).getByText("zoo-005")).toBeTruthy();
      expect(within(card).queryByText("zoo-002")).toBeNull();
      expect(within(card).getByText("Closed")).toBeTruthy();
      const link = within(card).getByRole("link", { name: "View q-index on Machines" });
      expect(new URL(link.getAttribute("href")!, "https://apas.test").searchParams.get("machine"))
        .toBe("machine-005");
      expect(within(card).queryByRole("button")).toBeNull();
    };
    expectPreferredCard();
    const liveMachines = ["005", "002"].map((suffix) => ({
      ...inventory,
      machine: { ...inventory.machine, machineId: `machine-${suffix}`, hostname: `zoo-${suffix}` },
      projects: [{ ...registeredProject, preferredMachineId: "machine-005" }],
    }));
    for (const machines of [liveMachines, [...liveMachines].reverse()]) {
      home.rerender({ ...home.props, machineListReceived: true, liveMachines: machines });
      expectPreferredCard();
    }
    home.rerender({
      ...home.props,
      machineListReceived: true,
      liveMachines: liveMachines.filter((entry) => entry.machine.machineId === "machine-002"),
    });
    const fallback = screen.getByRole("article", { name: "Registered project q-index" });
    expect(within(fallback).getByText("zoo-002")).toBeTruthy();
    const link = within(fallback).getByRole("link", { name: "View q-index on Machines" });
    expect(new URL(link.getAttribute("href")!, "https://apas.test").searchParams.get("machine"))
      .toBe("machine-002");
    expect(home.props.onOpenSession).not.toHaveBeenCalled();
    expect(home.props.onRebootDaemon).not.toHaveBeenCalled();
  });

  it("takes live registration metadata and removes bootstrap entries after an empty live roster", async () => {
    stubBootstrap({ sessions: [], machines: [bootstrapInventory] });
    const home = renderHomeWith({ active: true });
    await screen.findByRole("article", { name: "Registered project q-index" });

    home.rerender({
      ...home.props,
      machineListReceived: true,
      liveMachines: [{
        ...inventory,
        machine: { ...inventory.machine, hostname: "new-host" },
        projects: [{ ...registeredProject, name: "live-name", path: "/new/path", isRunning: true }],
      }],
    });
    const card = screen.getByRole("article", { name: "Registered project live-name" });
    expect(within(card).getByText("/new/path")).toBeTruthy();
    expect(within(card).getByText("new-host")).toBeTruthy();
    // Nobody has recorded a state, and its machine runs it: open.
    expect(within(card).getByText("Open")).toBeTruthy();
    expect(within(card).queryByText("Running")).toBeNull();
    expect(screen.queryByRole("article", { name: "Registered project q-index" })).toBeNull();

    // A recorded state wins over what runs: closed while the machine still
    // runs it, and open while it does not.
    for (const [openState, isRunning, label] of [["closed", true, "Closed"], ["open", false, "Open"]] as const) {
      home.rerender({
        ...home.props,
        machineListReceived: true,
        liveMachines: [{ ...inventory, projects: [{ ...registeredProject, isRunning, openState }] }],
      });
      expect(within(screen.getByRole("article", { name: "Registered project q-index" })).getByText(label)).toBeTruthy();
    }

    home.rerender({ ...home.props, machineListReceived: true, liveMachines: [] });
    expect(screen.queryByRole("article")).toBeNull();
    expect(screen.queryByRole("link", { name: /on Machines/ })).toBeNull();
    expect(screen.getByText("No coding sessions yet")).toBeTruthy();
  });

  it("deduplicates multi-host registrations and transitions to a newly arrived real session", async () => {
    stubBootstrap({
      sessions: [{ id: "existing-session", project_name: "existing", status: "ended", is_active: false }],
      machines: [],
    });
    const machines = [
      inventory,
      { ...inventory, machine: { ...inventory.machine, machineId: "second-host", hostname: "builder-two" } },
    ];
    const home = renderHomeWith({ active: true, machineListReceived: true, liveMachines: machines });
    await screen.findByRole("button", { name: "Open existing" });
    expect(screen.getAllByRole("article", { name: "Registered project q-index" })).toHaveLength(1);
    // A completed bootstrap must not hide a subsequently arriving live session.
    home.rerender({
      ...home.props,
      legacySessions: [session({
        id: "real-session",
        projectId: registeredProject.projectId,
        workingDir: registeredProject.path,
        hostname: "builder-q",
        panes: [{ pane_id: 7, kind: "terminal", provider: "codex", is_working: false }],
      })],
    });
    expect(screen.queryByRole("article", { name: "Registered project q-index" })).toBeNull();
    const sessionCard = screen.getByRole("button", { name: "Open q-index" });
    expect(screen.getAllByRole("button", { name: "Open q-index" })).toHaveLength(1);
    fireEvent.click(sessionCard);
    expect(home.props.onOpenSession).toHaveBeenCalledWith("real-session", "q-index");
    fireEvent.click(screen.getByRole("button", { name: "Idle sessions" }));
    expect(screen.getByRole("button", { name: "Open Terminal 7 in q-index" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "All projects" }));
    home.rerender(home.props);
    expect(screen.queryByRole("button", { name: "Open q-index" })).toBeNull();
    expect(screen.getAllByRole("article", { name: "Registered project q-index" })).toHaveLength(1);
    home.rerender({
      ...home.props,
      liveMachines: machines.map((machine) => ({ ...machine, projects: [] })),
    });
    expect(screen.queryByRole("article")).toBeNull();
  });

  it("does not duplicate bootstrap sessions or legacy session-as-project identities", async () => {
    stubBootstrap({
      sessions: [{
        id: "bootstrap-session",
        project_id: registeredProject.projectId,
        project_name: "q-index",
        status: "ended",
        is_active: false,
      }],
      machines: [bootstrapInventory],
    });
    const home = renderHomeWith({
      active: true,
      machineListReceived: true,
      liveMachines: [{
        ...inventory,
        projects: [registeredProject, { projectId: "legacy-session", path: "/workspace/legacy", isRunning: false }],
      }],
      legacySessions: [session({ id: "legacy-session", workingDir: "/workspace/legacy", isActive: false })],
    });
    await screen.findByRole("button", { name: "Open q-index" });
    expect(screen.getByRole("button", { name: "Open legacy" })).toBeTruthy();
    expect(screen.queryByRole("article")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open q-index" }));
    expect(home.props.onOpenSession).toHaveBeenCalledWith("bootstrap-session", "q-index");
  });

  it("never turns member-only bootstrap or live inventory into All projects membership", async () => {
    stubBootstrap({
      sessions: [],
      machines: [{
        ...bootstrapInventory, cluster_access: "member",
        projects: [{ ...bootstrapInventory.projects[0], preferred_machine_id: "machine-q" }],
      }],
    });
    const home = renderHomeWith({ active: true });
    await waitFor(() => expect(localStorage.getItem("apas_mobile_cluster_owner")).toBe("owner-q"));
    expect(screen.queryByRole("article")).toBeNull();
    expect(screen.queryByRole("button", { name: "Open q-index" })).toBeNull();
    home.rerender({
      ...home.props,
      machineListReceived: true,
      liveMachines: [{
        ...inventory, clusterAccess: "member",
        projects: [{ ...registeredProject, preferredMachineId: "machine-q" }],
      }],
    });
    expect(screen.queryByRole("article")).toBeNull();
    expect(screen.queryByRole("link", { name: /on Machines/ })).toBeNull();
    expect(home.props.onOpenSession).not.toHaveBeenCalled();

    home.rerender({
      ...home.props,
      machineListReceived: true,
      liveMachines: [{ ...inventory, clusterAccess: "member" }],
      legacySessions: [session({
        id: "shared-session",
        projectId: registeredProject.projectId,
        workingDir: registeredProject.path,
        isShared: true,
      })],
    });
    expect(screen.queryByRole("article")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open q-index" }));
    expect(home.props.onOpenSession).toHaveBeenCalledWith("shared-session", "q-index");
  });
});

describe("mobile local-folder targets", () => {
  it("uses the bootstrap capability before pushed inventory exists", async () => {
    stubBootstrap({ sessions: [], machines: [{
      machine: { machine_id: "local-machine", hostname: "local-host", last_seen: new Date().toISOString() },
      projects: [], cluster_owner_user_id: "owner", cluster_access: "owner",
      local_project_registration_available: true,
    }] });
    renderHome({ active: true });
    await waitFor(() => expect(localStorage.getItem("apas_mobile_cluster_owner")).toBe("owner"));
    fireEvent.click(screen.getByRole("button", { name: "More options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "New project" }));
    fireEvent.click(screen.getByRole("button", { name: "Existing folder" }));
    expect(screen.getByLabelText("Folder path on local-host")).toBeTruthy();
    expect(screen.queryByLabelText("Clone URL")).toBeNull();
    fireEvent.change(screen.getByLabelText("Folder path on local-host"), { target: { value: "/plain/folder" } });
    expect((screen.getByRole("button", { name: "Register folder" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("defaults an older bootstrap to unavailable", async () => {
    stubBootstrap({ sessions: [], machines: [{
      machine: { machine_id: "older", hostname: "older-host" },
      projects: [], cluster_owner_user_id: "owner", cluster_access: "owner",
    }] });
    renderHome({ active: true });
    await waitFor(() => expect(localStorage.getItem("apas_mobile_cluster_owner")).toBe("owner"));
    fireEvent.click(screen.getByRole("button", { name: "More options" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "New project" }));
    fireEvent.click(screen.getByRole("button", { name: "Existing folder" }));
    expect(screen.queryByLabelText(/Folder path on/)).toBeNull();
    expect((screen.getByRole("button", { name: "Register folder" }) as HTMLButtonElement).disabled).toBe(true);
  });
});
