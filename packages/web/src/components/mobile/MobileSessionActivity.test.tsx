import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi, type Mock } from "vitest";
import { handleServerMessage, paneWorkSummaryKey, useStore, type Message, type PaneConfig, type PaneWorkSummary } from "@/lib/store";
import { MobileSessionActivity, type MobileSessionActivityProps } from "./MobileSessionActivity";

vi.mock("@/components/tabs/TerminalPane", () => ({
  TerminalPane: ({ paneId }: { paneId: number }) => <div>Raw terminal pane {paneId}</div>,
}));

const initialStore = useStore.getInitialState();

function pane(overrides: Partial<PaneConfig> & Pick<PaneConfig, "pane_id">): PaneConfig {
  return {
    provider: "codex",
    mode: "interactive",
    session_id: `pane-session-${overrides.pane_id}`,
    is_paused: false,
    label: `Codex ${overrides.pane_id}`,
    ...overrides,
  };
}

function message(overrides: Partial<Message> & Pick<Message, "id">): Message {
  return {
    role: "assistant",
    content: "Implemented the requested change.",
    timestamp: new Date("2026-08-09T12:00:00Z"),
    outputType: { type: "text" },
    ...overrides,
  };
}

function summary(overrides: Partial<PaneWorkSummary> = {}): PaneWorkSummary {
  return {
    protocolVersion: 1,
    sessionId: "session-a",
    paneId: 3,
    windowStart: "2026-08-11T03:00:00Z",
    windowEnd: "2026-08-11T06:00:00Z",
    windowKind: "completed",
    status: "complete",
    summary: "Implemented the selected pane workflow and verified its focused behavior.",
    sourceDigest: "digest-3",
    sourceMessageCount: 5,
    attempts: 1,
    ...overrides,
  };
}

function seedStore(overrides: Record<string, unknown> = {}) {
  const loadSessionActivity = vi.fn();
  const loadPaneMessagesIfNeeded = vi.fn();
  const loadMoreMessages = vi.fn();
  const sendMessageToPane = vi.fn(() => ({ success: true }));
  const sendTerminalInput = vi.fn();
  const sendTerminalConversationMessage = vi.fn(initialStore.sendTerminalConversationMessage);
  const interruptPane = vi.fn();
  const approve = vi.fn();
  const reject = vi.fn();
  const answerPlanReview = vi.fn();
  const requestPaneDiff = vi.fn();
  const addPane = vi.fn(() => ({ success: true }));
  const listPaneWorkSummaries = vi.fn(() => true);
  const refreshPaneWorkSummary = vi.fn(() => true);
  const removePane = vi.fn();
  const rebootPane = vi.fn();
  const updatePaneLabel = vi.fn((paneId: number, label: string) => {
    useStore.setState((state) => ({
      paneConfigs: state.paneConfigs.map((candidate) =>
        candidate.pane_id === paneId ? { ...candidate, label } : candidate,
      ),
    }));
  });
  const openProject = vi.fn(() => true);

  act(() => {
    useStore.setState({
      ws: { readyState: WebSocket.OPEN, send: vi.fn() } as unknown as WebSocket,
      pendingTerminalDeliveries: [],
      sessionId: "session-a",
      sessions: [{
        id: "session-a",
        projectId: "project-a",
        workingDir: "/workspace/alpha",
        hostname: "builder",
        status: "active",
        isActive: true,
      }],
      paneConfigs: [pane({ pane_id: 3 })],
      paneMessages: { "3": [message({ id: "message-a" })] },
      messages: [],
      paneStatuses: {},
      paneHasMore: {},
      isAttached: true,
      answeredQuestions: new Map(),
      planReviewPending: [],
      projectPolicies: {
        "session-a": {
          teamAvailable: true,
          allowedLaunchProfiles: ["terminal:codex:official:default"],
          version: 1,
          projectSuspended: false,
          noncompliantPaneIds: [],
        },
      },
      paneDiffs: {},
      paneWorkSummaries: {},
      negotiatedCapabilities: new Set<string>(),
      loadSessionActivity,
      loadPaneMessagesIfNeeded,
      loadMoreMessages,
      sendMessageToPane,
      sendTerminalInput,
      sendTerminalConversationMessage,
      interruptPane,
      approve,
      reject,
      answerPlanReview,
      requestPaneDiff,
      addPane,
      listPaneWorkSummaries,
      refreshPaneWorkSummary,
      removePane,
      rebootPane,
      updatePaneLabel,
      openProject,
      ...overrides,
    });
  });

  return {
    addPane,
    answerPlanReview,
    approve,
    interruptPane,
    loadMoreMessages,
    loadPaneMessagesIfNeeded,
    loadSessionActivity,
    listPaneWorkSummaries,
    reject,
    requestPaneDiff,
    refreshPaneWorkSummary,
    rebootPane,
    removePane,
    sendMessageToPane,
    sendTerminalConversationMessage,
    sendTerminalInput,
    openProject,
    updatePaneLabel,
  };
}

function renderActivity(overrides: Partial<MobileSessionActivityProps> = {}) {
  const props: MobileSessionActivityProps = {
    connected: true,
    onBack: vi.fn(),
    onReconnect: vi.fn(),
    ...overrides,
  };
  render(<MobileSessionActivity {...props} />);
  return props;
}

beforeEach(() => {
  Element.prototype.scrollIntoView = vi.fn();
  for (let index = localStorage.length - 1; index >= 0; index -= 1) {
    const key = localStorage.key(index);
    if (key?.startsWith("apas_mobile_activity_scroll:") || key?.startsWith("apas_mobile_selected_pane:")) {
      localStorage.removeItem(key);
    }
  }
  seedStore();
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  act(() => useStore.setState(initialStore, true));
});

describe("MobileSessionActivity", () => {
  it("opens project Overview without sending pane commands", async () => {
    const actions = seedStore({ projectPolicies: {} });
    renderActivity();
    const overview = screen.getByRole("button", { name: "Project overview" });
    const paneTab = screen.getByRole("button", { name: "Codex 3" });
    actions.loadPaneMessagesIfNeeded.mockClear();

    fireEvent.click(overview);

    await waitFor(() => expect(overview.getAttribute("aria-pressed")).toBe("true"));
    expect(screen.queryByRole("button", { name: "More actions" })).toBeNull();
    expect(actions.loadPaneMessagesIfNeeded).not.toHaveBeenCalled();
    expect(actions.removePane).not.toHaveBeenCalled();
    expect(actions.rebootPane).not.toHaveBeenCalled();
    expect(actions.sendMessageToPane).not.toHaveBeenCalled();
    expect(actions.sendTerminalInput).not.toHaveBeenCalled();

    fireEvent.click(paneTab);

    expect(await screen.findByRole("button", { name: "More actions" })).toBeTruthy();
    expect(overview.getAttribute("aria-pressed")).toBe("false");
  });

  it("keeps the raw terminal mounted while visiting the worker Overview and returning", async () => {
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 9, kind: "terminal", label: "Retained TTY" })],
      paneMessages: { "9": [] }, projectPolicies: {},
    });
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open raw terminal" }));
    const terminal = await screen.findByText("Raw terminal pane 9");
    fireEvent.click(screen.getByRole("button", { name: "Project overview" }));
    expect(screen.getByText("Raw terminal pane 9")).toBe(terminal);
    expect(terminal.closest("[hidden]")).not.toBeNull();
    // The Overview is the workspace's own page, not the Jobs page, and has no
    // button back to the tabs: its tab row and the chips above lead there.
    expect(screen.getByRole("region", { name: "Project overview" }).classList.contains("jobs-app")).toBe(false);
    expect(screen.queryByRole("button", { name: "Back to interactive agents" })).toBeNull();
    const panel = screen.getByRole("region", { name: "Interactive project" });
    expect(within(panel).getByRole("heading", { name: "Tabs" })).toBeTruthy();
    fireEvent.click(within(panel).getByRole("button", { name: /Retained TTY/ }));
    expect(screen.queryByRole("region", { name: "Project overview" })).toBeNull();
    expect(screen.getByText("Raw terminal pane 9")).toBe(terminal);
    expect(useStore.getState().sessionId).toBe("session-a");
    expect(actions.addPane).not.toHaveBeenCalled();
    expect(actions.removePane).not.toHaveBeenCalled();
    expect(actions.rebootPane).not.toHaveBeenCalled();
    expect(actions.sendTerminalInput).not.toHaveBeenCalled();
  });

  it("hides the previous terminal when selecting read-only bot history without destroying it", async () => {
    const actions = seedStore({
      paneConfigs: [
        pane({ pane_id: 9, kind: "terminal", label: "Retained TTY" }),
        pane({ pane_id: 3, mode: "deadloop", label: "Earlier bot" }),
      ],
      paneMessages: { "9": [], "3": [] },
    });
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "Retained TTY" }));
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open raw terminal" }));
    const terminal = await screen.findByText("Raw terminal pane 9");

    fireEvent.click(screen.getByRole("button", { name: "Earlier bot" }));
    expect(screen.queryByRole("region", { name: "Mobile terminal" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Send Enter" })).toBeNull();
    expect(screen.getByPlaceholderText("Legacy bot history is read-only")).toHaveProperty("disabled", true);
    expect(terminal.isConnected).toBe(true);
    expect(actions.sendTerminalInput).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Retained TTY" }));
    expect(screen.getByRole("region", { name: "Mobile terminal" })).toBeTruthy();
    expect(screen.getByText("Raw terminal pane 9")).toBe(terminal);
  });

  it("keeps an empty pane roster in the mobile worker Overview", () => {
    const actions = seedStore({ paneConfigs: [], paneMessages: {}, paneListReceived: true, projectPolicies: {} });
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "Project overview" }));
    expect(screen.getByText("No tabs yet. Use + to add an interactive agent. Workers do not create tabs.")).toBeTruthy();
    expect(useStore.getState().paneConfigs).toEqual([]);
    expect(actions.addPane).not.toHaveBeenCalled();
    expect(useStore.getState().sessionId).toBe("session-a");
  });

  it("keeps Open project and Manage project reachable from the Overview of a project with no tabs", () => {
    const actions = seedStore({
      paneConfigs: [],
      paneMessages: {},
      paneListReceived: true,
      projectPolicies: {},
      sessions: [{
        id: "session-a",
        projectId: "project-a",
        workingDir: "/workspace/alpha",
        hostname: "builder-a",
        status: "offline",
        isActive: false,
      }],
      isAttached: false,
      machines: [{
        machine: { machineId: "machine-a", hostname: "builder-a", os: "linux", arch: "x86_64" },
        projects: [{ projectId: "project-a", path: "/workspace/alpha", isRunning: false }],
      }],
    });
    renderActivity();
    const overview = screen.getByRole("button", { name: "Project overview" });
    fireEvent.click(overview);
    expect(overview.getAttribute("aria-pressed")).toBe("true");

    // No tab chip leads back, so the actions stay on the Overview.
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    const sheet = screen.getByRole("dialog", { name: "Pane actions" });
    expect(within(sheet).getByRole("button", { name: "Close this pane" })).toHaveProperty("disabled", true);
    expect(within(sheet).getByRole("button", { name: "Reboot this pane" })).toHaveProperty("disabled", true);
    fireEvent.click(within(sheet).getByRole("button", { name: "Open project" }));
    expect(screen.getByRole("dialog", { name: "Open alpha?" })).toBeTruthy();
    expect(actions.openProject).not.toHaveBeenCalled();
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(actions.openProject).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Manage project" }));
    expect(screen.getByRole("dialog", { name: "Manage project" })).toBeTruthy();
    expect(actions.addPane).not.toHaveBeenCalled();
  });

  it("retains legacy bot instructions without offering bot sends or steering", () => {
    const actions = seedStore({ paneConfigs: [pane({ pane_id: 3, mode: "deadloop", prompt: "Original bot responsibility" })] });
    renderActivity();
    expect(screen.getByPlaceholderText("Legacy bot history is read-only")).toHaveProperty("disabled", true);
    fireEvent.click(screen.getByText("Earlier bot instructions"));
    expect(screen.getByText("Original bot responsibility")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Draft autonomous worker from this bot" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^(Start Bot|Stop Bot|Force Stop)$/ })).toBeNull();
    expect(actions.sendMessageToPane).not.toHaveBeenCalled();
    expect(actions.sendTerminalInput).not.toHaveBeenCalled();
  });

  it("answers native OMP questions from the mobile pane and settles from the recorded result without a duplicate result card", () => {
    const sent: Record<string, unknown>[] = [];
    seedStore({
      paneConfigs: [pane({ pane_id: 3, provider: "omp", kind: "terminal", label: "OMP native" })],
      paneMessages: {},
      ompQuestions: new Map(),
      ws: { readyState: WebSocket.OPEN, send: (raw: string) => sent.push(JSON.parse(raw)) },
    });
    const toolUseId = "omp:3:native:mobile-ask";
    const dialogId = "22222222-2222-4222-8222-222222222222";
    act(() => handleServerMessage({
      type: "stream_message", session_id: "session-a", pane_id: 3,
      message: { type: "assistant", message: { content: [{
        type: "tool_use", id: toolUseId, name: "AskUserQuestion",
        input: { provider: "omp", omp: { dialog_id: dialogId }, questions: [
          { id: "mobile-question", question: "Choose on mobile", options: [{ label: "One, two" }], multiSelect: true },
        ] },
      }] } },
    }, useStore.setState, useStore.getState));
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "One, two" }));
    fireEvent.change(screen.getByRole("textbox", { name: /Custom answer for question 1/ }), { target: { value: "Mobile custom" } });
    fireEvent.click(screen.getByRole("button", { name: "Submit" }));
    const submission = sent.find((frame) => frame.type === "answer_omp_question");
    expect(submission).toMatchObject({
      session_id: "session-a", pane_id: 3, tool_use_id: toolUseId, dialog_id: dialogId,
      answers: [{ id: "mobile-question", selectedOptions: ["One, two"], customInput: "Mobile custom" }],
    });
    expect(screen.queryByText("Answer recorded by OMP")).toBeNull();
    act(() => handleServerMessage({
      type: "stream_message", session_id: "session-a", pane_id: 3,
      message: { type: "user", message: { content: [{
        type: "tool_result", tool_use_id: toolUseId,
        content: JSON.stringify({ type: "omp_question_result", status: "answered", results: [
          { id: "mobile-question", question: "Choose on mobile", options: ["One, two"], multi: true, selectedOptions: [], customInput: "Actual terminal answer" },
        ] }),
      }] } },
    }, useStore.setState, useStore.getState));
    expect(screen.getByText("Answer recorded by OMP")).toBeTruthy();
    expect(screen.getByText("Actual terminal answer")).toBeTruthy();
    expect(screen.queryByText(/"omp_question_result"/)).toBeNull();
    expect(screen.getByText("Choose on mobile").closest("article")?.className).not.toContain("border-amber-400");
  });

  it("renders a native-style activity timeline instead of the desktop tab view", async () => {
    const actions = seedStore();
    renderActivity();

    expect(screen.getByRole("heading", { name: "alpha" })).toBeTruthy();
    const agentCard = screen.getByText("Implemented the requested change.").closest("article");
    expect(agentCard?.querySelector("[data-message-line] time")).toBeTruthy();
    expect(screen.queryByText("agent")).toBeNull();
    expect(screen.queryByText("Pane 3")).toBeNull();
    expect(screen.getByRole("button", { name: "Codex 3" })).toBeTruthy();
    expect(actions.loadSessionActivity).toHaveBeenCalledWith("session-a");
    await waitFor(() => expect(screen.getByPlaceholderText("Steer this session and pane")).toBeTruthy());
  });

  it("keeps a desktop Codex turn visible when an older history reply arrives on the open phone", () => {
    seedStore({ paneConfigs: [pane({ pane_id: 3, kind: "terminal" })] });
    renderActivity();
    const deliver = (frame: Record<string, unknown>) => act(() => {
      handleServerMessage({ ...frame, session_id: "session-a" }, useStore.setState, useStore.getState);
    });
    const stored = (id: string, role: string, content: string, fraction: string) => ({
      id, role, content, pane_id: 3, message_type: "text",
      created_at: `2026-08-09T12:05:00.${fraction}+00:00`,
    });
    const previous = stored("old", "assistant", "Earlier turn", "123000");
    const prompt = stored("prompt", "user", "Prompt typed on desktop", "123100");
    const reply = stored("reply", "assistant", "Codex reply from desktop", "123200");
    deliver({ type: "user_input", pane_id: 3, text: prompt.content, created_at: prompt.created_at });
    deliver({
      type: "stream_message", pane_id: 3, created_at: reply.created_at,
      message: { type: "assistant", message: { content: [{ type: "text", text: reply.content }] } },
    });
    const log = within(screen.getByRole("log", { name: "Conversation activity" }));
    expect(log.getByText(prompt.content)).toBeTruthy();
    expect(log.getByText(reply.content)).toBeTruthy();

    // A history read started before either live frame. The next one includes both.
    deliver({ type: "session_messages", messages: [previous] });
    expect(log.getByText(prompt.content)).toBeTruthy();
    expect(log.getByText(reply.content)).toBeTruthy();
    deliver({ type: "session_messages", messages: [previous, prompt, reply] });
    expect(log.getAllByText(prompt.content)).toHaveLength(1);
    expect(log.getAllByText(reply.content)).toHaveLength(1);
    expect(useStore.getState().paneMessages["3"].slice(-2).map((item) => item.id)).toEqual(["prompt", "reply"]);
  });

  it("requests missed activity on reconnect while the same project stays open", () => {
    const { loadSessionActivity } = seedStore();
    const props = { onBack: vi.fn(), onReconnect: vi.fn() };
    const view = render(<MobileSessionActivity {...props} connected />);
    loadSessionActivity.mockClear();
    view.rerender(<MobileSessionActivity {...props} connected={false} />);
    expect(loadSessionActivity).not.toHaveBeenCalled();
    view.rerender(<MobileSessionActivity {...props} connected />);
    expect(loadSessionActivity).toHaveBeenCalledExactlyOnceWith("session-a");
  });

  it("hides routine result bookkeeping but keeps real system errors", () => {
    seedStore({
      paneMessages: {
        "3": [
          message({
            id: "result-metadata",
            role: "system",
            content: "success - Cost: $0.0123, Duration: 4567ms",
            outputType: { type: "system" },
          }),
          message({
            id: "system-error",
            role: "system",
            content: "Claude could not continue because the session expired.",
            outputType: { type: "error" },
          }),
        ],
      },
    });
    renderActivity();

    expect(screen.queryByText("Session update")).toBeNull();
    expect(screen.queryByText(/Cost: \$0\.0123/)).toBeNull();
    expect(screen.getByText("Claude could not continue because the session expired.")).toBeTruthy();
  });

  it("shows the selected pane's live working state above the composer", () => {
    seedStore({ paneStatuses: { "3": "Editing src/session.ts…" } });
    renderActivity();

    expect(screen.getByRole("status").textContent).toBe("Editing src/session.ts…");
    expect(screen.getByRole("button", { name: "Codex 3 · working" })).toBeTruthy();
  });

  it("shows a pending answer without a working spinner", () => {
    seedStore({ paneStatuses: { "3": "Pending answer" } });
    renderActivity();

    const status = screen.getByRole("status");
    expect(status.textContent).toBe("Pending answer");
    expect(status.querySelector(".animate-spin")).toBeNull();
    expect(screen.getByRole("button", { name: "Codex 3 · pending answer" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Codex 3 · working" })).toBeNull();
  });

  describe("conversation position", () => {
    const log = () => screen.getByRole("log", { name: "Conversation activity" });
    const select = (id: number) => fireEvent.click(screen.getByRole("button", { name: `Codex ${id}` }));
    const readAt = (top: number) => {
      const element = log();
      element.scrollTop = top;
      fireEvent.scroll(element);
    };

    beforeEach(() => {
      vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(1000);
      vi.spyOn(Element.prototype, "clientHeight", "get").mockReturnValue(200);
    });

    it("opens a new conversation at the newest activity", () => {
      renderActivity();
      expect(log().scrollTop).toBe(800);
    });

    it("restores the remembered position instead of returning to the oldest activity", () => {
      localStorage.setItem("apas_mobile_activity_scroll:session-a:3", JSON.stringify({
        scrollTop: 275,
        followNewest: false,
      }));
      renderActivity();
      expect(log().scrollTop).toBe(275);
    });

    it("retries a saved offset when the initial history is too short to reach it", () => {
      localStorage.setItem("apas_mobile_activity_scroll:session-a:3", JSON.stringify({
        scrollTop: 600,
        followNewest: false,
      }));
      const height = vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(300);
      renderActivity();
      expect(log().scrollTop).toBe(100);
      fireEvent.scroll(log());
      height.mockReturnValue(1700);
      act(() => useStore.setState({ paneMessages: {
        "3": [message({ id: "earlier" }), message({ id: "message-a" })],
      } }));
      expect(log().scrollTop).toBe(600);
    });

    it("keeps each pane's reading position through rapid switches and an empty conversation", () => {
      seedStore({
        paneConfigs: [3, 4, 5].map((pane_id) => pane({ pane_id })),
        paneMessages: {
          "3": [message({ id: "three" })],
          "4": [message({ id: "four" })],
          "5": [],
        },
      });
      renderActivity();
      readAt(275);
      select(4);
      expect(log().scrollTop).toBe(800);
      readAt(580);
      select(3);
      expect(log().scrollTop).toBe(275);
      select(4);
      expect(log().scrollTop).toBe(580);

      // Switch before the debounced save. The next pane's loading state
      // must not replace a reading position with zero.
      readAt(335);
      select(5);
      readAt(0);
      select(4);
      expect(log().scrollTop).toBe(335);
      expect(localStorage.getItem("apas_mobile_activity_scroll:session-a:5")).toBeNull();

      cleanup();
      renderActivity();
      expect(log().scrollTop).toBe(335);
      select(3);
      expect(log().scrollTop).toBe(275);
    });

    it("preserves each pane's follow setting when new replies arrive in the background", () => {
      const three = [message({ id: "three" })];
      const four = [message({ id: "four" })];
      seedStore({
        paneConfigs: [pane({ pane_id: 3 }), pane({ pane_id: 4 })],
        paneMessages: { "3": three, "4": four },
      });
      renderActivity();
      readAt(300);
      select(4);
      readAt(780);
      select(3);
      vi.spyOn(Element.prototype, "scrollHeight", "get").mockReturnValue(1500);
      act(() => useStore.setState({ paneMessages: {
        "3": [...three, message({ id: "reply-3" })],
        "4": [...four, message({ id: "reply-4" })],
      } }));
      expect(log().scrollTop).toBe(300);
      select(4);
      expect(log().scrollTop).toBe(1300);
      select(3);
      expect(log().scrollTop).toBe(300);
    });

    it("keeps older and expanded cards above the reading position across pane switches", () => {
      const history = Array.from({ length: 82 }, (_, i) =>
        message({ id: String(i), content: i === 2 ? "Expandable reply\nMore detail" : `Turn ${i}.` }));
      seedStore({
        paneConfigs: [pane({ pane_id: 3 }), pane({ pane_id: 4 })],
        paneMessages: { "3": history },
      });
      renderActivity();
      expect(screen.queryByText("Turn 0.")).toBeNull();
      const reply = () => screen.getByRole("button", { name: /Expandable reply/ });
      fireEvent.click(reply());
      readAt(300);
      select(4);
      act(() => useStore.setState({ paneMessages: { "3": [...history, message({ id: "new" })] } }));
      select(3);
      expect(reply().getAttribute("aria-expanded")).toBe("true");
      expect(log().scrollTop).toBe(300);
      fireEvent.click(screen.getByText("Show earlier loaded activity"));
      readAt(175);
      select(4);
      select(3);
      expect(screen.getByText("Turn 0.")).toBeTruthy();
      expect(log().scrollTop).toBe(175);
    });

    it("ignores scroll events while hidden and works without persistent storage", () => {
      vi.spyOn(Storage.prototype, "setItem").mockImplementation(() => { throw new Error("storage unavailable"); });
      seedStore({
        paneConfigs: [pane({ pane_id: 3 }), pane({ pane_id: 4 })],
        paneMessages: { "3": [message({ id: "three" })], "4": [message({ id: "four" })] },
      });
      renderActivity();
      readAt(310);
      const hidden = log();
      fireEvent.click(screen.getByRole("button", { name: "Project overview" }));
      hidden.scrollTop = 0;
      fireEvent.scroll(hidden);
      select(4);
      select(3);
      expect(log().scrollTop).toBe(310);
    });

    it("restores the conversation position after returning from Raw terminal", async () => {
      seedStore({
        paneConfigs: [pane({ pane_id: 9, kind: "terminal", label: "Codex TTY" })],
        paneMessages: { "9": [message({ id: "terminal-message" })] },
      });
      renderActivity();
      readAt(275);
      fireEvent.click(screen.getByRole("button", { name: "More actions" }));
      fireEvent.click(screen.getByRole("button", { name: "Open raw terminal" }));
      expect(await screen.findByRole("region", { name: "Mobile terminal" })).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: /Conversation/ }));
      expect(log().scrollTop).toBe(275);
    });
  });

  it("shows only the selected pane and restores the last selected pane", async () => {
    seedStore({
      paneConfigs: [
        pane({ pane_id: 3, label: "Codex 3" }),
        pane({ pane_id: 4, label: "Claude 4", provider: "claude" }),
      ],
      paneMessages: {
        "3": [message({ id: "pane-3-message", content: "Only pane three" })],
        "4": [message({ id: "pane-4-message", content: "Only pane four" })],
      },
    });
    renderActivity();

    expect(await screen.findByText("Only pane three")).toBeTruthy();
    expect(screen.queryByText("Only pane four")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Claude 4" }));
    expect(await screen.findByText("Only pane four")).toBeTruthy();
    expect(screen.queryByText("Only pane three")).toBeNull();

    cleanup();
    seedStore({
      paneConfigs: [
        pane({ pane_id: 3, label: "Codex 3" }),
        pane({ pane_id: 4, label: "Claude 4", provider: "claude" }),
      ],
      paneMessages: {
        "3": [message({ id: "pane-3-message", content: "Only pane three" })],
        "4": [message({ id: "pane-4-message", content: "Only pane four" })],
      },
    });
    renderActivity();
    await waitFor(() => expect(screen.getByRole("button", { name: "Claude 4" }).getAttribute("aria-pressed")).toBe("true"));
    expect(screen.getByText("Only pane four")).toBeTruthy();
    expect(screen.queryByText("Only pane three")).toBeNull();
  });

  it("sends follow-up instructions to the selected pane", async () => {
    const actions = seedStore();
    renderActivity();
    const composer = await screen.findByPlaceholderText("Steer this session and pane");

    fireEvent.change(composer, { target: { value: "Please run the focused tests." } });
    fireEvent.click(screen.getByRole("button", { name: "Send follow-up" }));

    expect(actions.sendMessageToPane).toHaveBeenCalledWith("Please run the focused tests.", 3);
    expect((composer as HTMLTextAreaElement).value).toBe("");
  });

  it("shows the text of messages sent by the user instead of a generic title", () => {
    seedStore({
      paneMessages: {
        "3": [message({
          id: "user-message",
          role: "user",
          content: "Hello, 123",
        })],
      },
    });
    renderActivity();

    const card = screen.getByText("Hello, 123").closest("article");
    expect(card).toBeTruthy();
    expect(card?.className).toContain("ml-10");
    expect(card?.className).toContain("bg-[#eeecff]");
    expect(card?.textContent).not.toContain("Pane 3");
    expect(card?.textContent).not.toContain("instruction");
    const messageLine = card?.querySelector("[data-message-line]");
    expect(messageLine?.textContent).toContain("Hello, 123");
    expect(messageLine?.querySelector("time")).toBeTruthy();
    expect(card?.querySelector("[data-message-header]")).toBeNull();
    expect(screen.queryByText("Instruction sent")).toBeNull();
  });

  /// The message is the one thing this screen exists to show, and it was being
  /// rendered below the 16px mobile body baseline — small enough to be hard to
  /// read on a phone. A refactor that quietly puts it back to text-sm should
  /// fail here rather than ship.
  it("renders message text at the mobile body size, not smaller", () => {
    seedStore({
      paneMessages: {
        "3": [message({ id: "readable", role: "assistant", content: "Readable body text" })],
      },
    });
    renderActivity();

    const card = screen.getByText(/Readable body text/).closest("article");
    const messageLine = card?.querySelector("[data-message-line] p");
    expect(messageLine).toBeTruthy();

    const classes = messageLine?.className ?? "";
    expect(classes).toContain("text-base");
    expect(classes).not.toContain("text-sm");
    expect(classes).not.toContain("text-xs");
  });

  it("renders a Codex table before expanding the reply and keeps all data rows", () => {
    seedStore({ paneMessages: { "3": [message({ id: "reply", content:
      "Results\n\n| Command | Result |\n| :--- | ---: |\n| `first` | 10 |\n| second | 20 |" })] } });
    renderActivity();
    const table = within(screen.getByRole("table"));
    expect(table.getAllByRole("columnheader")).toHaveLength(2);
    expect(table.getAllByRole("row")).toHaveLength(3);
    expect(table.getByRole("cell", { name: "first" })).toBeTruthy();
    expect(table.getByRole("cell", { name: "20" })).toBeTruthy();
  });

  it("keeps a table scrolled sideways when another reply arrives", () => {
    const reply = message({ id: "table", content: "| Name | Value |\n| --- | --- |\n| A | B |" });
    seedStore({ paneMessages: { "3": [reply] } });
    renderActivity();
    const scroller = screen.getByRole("table").parentElement!;
    scroller.scrollLeft = 180;
    act(() => useStore.setState({ paneMessages: { "3": [reply, message({ id: "next", content: "Finished." })] } }));
    expect(screen.getByText("Finished.")).toBeTruthy();
    expect(screen.getByRole("table").parentElement).toBe(scroller);
    expect(scroller.scrollLeft).toBe(180);
  });

  it("sends from the mobile Codex composer on Enter and keeps Shift+Enter for a newline", () => {
    const actions = seedStore({ paneConfigs: [pane({ pane_id: 3, kind: "terminal" })] });
    renderActivity();
    const box = screen.getByPlaceholderText("Message this terminal conversation");
    fireEvent.change(box, { target: { value: "check this" } });
    fireEvent.keyDown(box, { key: "Enter", shiftKey: true });
    fireEvent.keyDown(box, { key: "Enter", isComposing: true });
    expect(actions.sendTerminalConversationMessage).not.toHaveBeenCalled();
    fireEvent.keyDown(box, { key: "Enter" });
    expect(actions.sendTerminalConversationMessage).toHaveBeenCalledExactlyOnceWith(3, "check this");
  });

  it("expands agent detail to a full-width panel outside the toggle button", () => {
    seedStore({
      paneMessages: {
        "3": [message({
          id: "tool-message",
          content: "Running a focused command",
          outputType: {
            type: "tool_use",
            tool: "Bash",
            input: { command: "npm test -- MobileSessionActivity" },
          },
        })],
      },
    });
    renderActivity();

    const toggle = screen.getByRole("button", { name: /Using Bash/ });
    expect(toggle.getAttribute("aria-expanded")).toBe("false");
    fireEvent.click(toggle);

    const detail = screen.getByText(/npm test -- MobileSessionActivity/);
    expect(detail.tagName).toBe("PRE");
    expect(detail.className).toContain("w-full");
    expect(detail.className).toContain("min-w-0");
    expect(detail.className).toContain("max-w-full");
    expect(toggle.contains(detail)).toBe(false);
    expect(toggle.getAttribute("aria-expanded")).toBe("true");
  });

  it("keeps approval decisions actionable in the activity timeline", () => {
    const approval = message({
      id: "approval",
      content: "Permission required",
      outputType: {
        type: "approval_request",
        toolCallId: "tool-call-1",
        tool: "Bash",
        description: "Run npm test",
      },
    });
    const actions = seedStore({ paneMessages: { "3": [approval] } });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "Approve" }));
    expect(actions.approve).toHaveBeenCalledWith("tool-call-1");
    fireEvent.click(screen.getByRole("button", { name: "Reject" }));
    expect(actions.reject).toHaveBeenCalledWith("tool-call-1");
  });

  it("defaults terminal panes to a writable conversation and keeps raw terminal secondary", async () => {
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 9, kind: "terminal", label: "Codex TTY" })],
      paneMessages: { "9": [] },
    });
    renderActivity();

    await waitFor(() => expect(screen.getByRole("button", { name: /Codex TTY/ }).getAttribute("aria-pressed")).toBe("true"));
    const composer = screen.getByPlaceholderText("Message this terminal conversation");
    expect((composer as HTMLTextAreaElement).disabled).toBe(false);
    expect(screen.queryByText(/Conversation mode/)).toBeNull();
    expect(screen.queryByRole("button", { name: "Review" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Interrupt" })).toBeNull();
    fireEvent.change(composer, { target: { value: "Please summarize the current state." } });
    fireEvent.click(screen.getByRole("button", { name: "Send conversation message" }));
    expect(actions.sendTerminalConversationMessage).toHaveBeenCalledWith(9, "Please summarize the current state.");
    expect(actions.sendTerminalInput).not.toHaveBeenCalled();
    expect(actions.sendMessageToPane).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open raw terminal" }));
    expect(await screen.findByRole("region", { name: "Mobile terminal" })).toBeTruthy();
    expect(screen.getByRole("toolbar", { name: "Terminal keys" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Send Arrow Down" }));
    expect(actions.sendTerminalInput).toHaveBeenCalledWith(9, "\x1b[B");
  });

  it("renames the selected conversation with a trimmed label and closes the editor", async () => {
    const actions = seedStore({
      paneConfigs: [
        pane({ pane_id: 3, label: "Implementer" }),
        pane({ pane_id: 4, label: "Reviewer" }),
      ],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "Reviewer" }));
    await waitFor(() => expect(screen.getByRole("button", { name: "Reviewer" }).getAttribute("aria-pressed")).toBe("true"));
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Rename conversation" }));

    const input = screen.getByLabelText("Conversation name") as HTMLInputElement;
    expect(input.value).toBe("Reviewer");
    expect(document.activeElement).toBe(input);
    fireEvent.change(input, { target: { value: "  Release reviewer  " } });
    fireEvent.click(screen.getByRole("button", { name: "Save conversation name" }));

    expect(actions.updatePaneLabel).toHaveBeenCalledWith(4, "Release reviewer");
    expect(screen.queryByRole("dialog", { name: /Rename Reviewer/ })).toBeNull();
    expect(screen.getByRole("button", { name: "Release reviewer" })).toBeTruthy();
  });

  it("cancels and backdrop-dismisses renames without changing the pane", () => {
    const actions = seedStore({ paneConfigs: [pane({ pane_id: 3, label: "Implementer" })] });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Rename conversation" }));
    fireEvent.change(screen.getByLabelText("Conversation name"), { target: { value: "Discard me" } });
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(actions.updatePaneLabel).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Rename conversation" }));
    const dialog = screen.getByRole("dialog", { name: "Rename Implementer" });
    fireEvent.change(screen.getByLabelText("Conversation name"), { target: { value: "Discard this too" } });
    fireEvent.click(dialog.parentElement!);

    expect(actions.updatePaneLabel).not.toHaveBeenCalled();
    expect(screen.queryByRole("dialog", { name: "Rename Implementer" })).toBeNull();
  });

  it("rejects an empty conversation name", () => {
    const actions = seedStore({ paneConfigs: [pane({ pane_id: 3, label: "Implementer" })] });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Rename conversation" }));
    fireEvent.change(screen.getByLabelText("Conversation name"), { target: { value: "   " } });
    const save = screen.getByRole("button", { name: "Save conversation name" });

    expect(save).toHaveProperty("disabled", true);
    fireEvent.click(save);
    expect(actions.updatePaneLabel).not.toHaveBeenCalled();
    expect(screen.getByRole("dialog", { name: "Rename Implementer" })).toBeTruthy();
  });

  it("disables rename without connectivity, a running project, or a selected pane", () => {
    seedStore();
    renderActivity({ connected: false });
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    expect(screen.getByRole("button", { name: "Rename conversation" })).toHaveProperty("disabled", true);

    cleanup();
    seedStore({
      sessions: [{
        id: "session-a",
        projectId: "project-a",
        workingDir: "/workspace/alpha",
        hostname: "builder",
        status: "offline",
        isActive: false,
      }],
      isAttached: false,
    });
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    expect(screen.getByRole("button", { name: "Rename conversation" })).toHaveProperty("disabled", true);

    cleanup();
    seedStore({ paneConfigs: [], paneMessages: {} });
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    expect(screen.getByRole("button", { name: "Rename conversation" })).toHaveProperty("disabled", true);
  });

  it("keeps the captured rename target and dismisses if that pane disappears", async () => {
    const actions = seedStore({
      paneConfigs: [
        pane({ pane_id: 3, label: "Implementer" }),
        pane({ pane_id: 4, label: "Reviewer" }),
      ],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Rename conversation" }));
    // Programmatically changing the selection behind the modal must not
    // retarget the edit that already names Implementer.
    fireEvent.click(screen.getByRole("button", { name: "Reviewer" }));
    fireEvent.change(screen.getByLabelText("Conversation name"), { target: { value: "Primary implementer" } });
    fireEvent.click(screen.getByRole("button", { name: "Save conversation name" }));
    expect(actions.updatePaneLabel).toHaveBeenCalledWith(3, "Primary implementer");

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Rename conversation" }));
    act(() => useStore.setState({ paneConfigs: [pane({ pane_id: 3, label: "Primary implementer" })] }));

    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Rename Reviewer" })).toBeNull());
    expect(actions.updatePaneLabel).toHaveBeenCalledTimes(1);
  });

  it("disables raw-terminal keys while the mobile transport is disconnected", async () => {
    seedStore({
      isAttached: false,
      paneConfigs: [pane({ pane_id: 9, kind: "terminal", label: "Codex TTY" })],
      paneMessages: { "9": [] },
    });
    renderActivity({ connected: false });

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open raw terminal" }));
    expect(await screen.findByRole("button", { name: "Send Arrow Down" })).toHaveProperty("disabled", true);
  });

  it("keeps the conversation field writable while offline so a message can be drafted", async () => {
    const actions = seedStore({
      isAttached: false,
      paneConfigs: [pane({ pane_id: 9, kind: "terminal", label: "Codex TTY" })],
      paneMessages: { "9": [] },
    });
    renderActivity({ connected: false });

    const composer = await screen.findByPlaceholderText("Message this terminal conversation");
    expect((composer as HTMLTextAreaElement).disabled).toBe(false);
    fireEvent.change(composer, { target: { value: "Keep this draft" } });
    expect((composer as HTMLTextAreaElement).value).toBe("Keep this draft");
    expect(screen.getByText(/keep drafting while offline/i)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Send conversation message" }).hasAttribute("disabled")).toBe(true);
    expect(actions.sendTerminalInput).not.toHaveBeenCalled();
  });

  it("opens project management from the session screen", () => {
    seedStore({
      projectFlags: {
        "session-a": {
          autoApproveTodos: false,
          autoMergePrs: false,
          teamEnabled: true,
          disallowedTabTypes: [],
        },
      },
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Manage project" }));
    expect(screen.getByRole("dialog", { name: "Manage project" })).toBeTruthy();
  });

  it("says a terminal pane has not started a conversation, rather than looking quiet", () => {
    // The reported case: a Codex pane sitting at "resume a previous session?"
    // was indistinguishable from a healthy agent with nothing to say.
    seedStore({
      paneConfigs: [pane({ pane_id: 3, kind: "terminal" })],
      paneMessages: {},
    });
    renderActivity();

    expect(screen.getByText(/hasn't started a conversation yet/)).toBeTruthy();
    expect(screen.getByText(/resume a previous session/)).toBeTruthy();
    expect(screen.queryByText("No activity yet")).toBeNull();
    expect(
      screen.getByRole("button", { name: "Open raw terminal to finish setting up this agent" }),
    ).toBeTruthy();
  });

  it("keeps the plain empty state for a pane that is not a terminal", () => {
    seedStore({
      paneConfigs: [pane({ pane_id: 3, kind: "agent" })],
      paneMessages: {},
    });
    renderActivity();

    expect(screen.getByText("No activity yet")).toBeTruthy();
    expect(screen.queryByText(/hasn't started a conversation yet/)).toBeNull();
  });

  it("flags a message the agent never recorded, once the grace period passes", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      const actions = seedStore({
        paneConfigs: [pane({ pane_id: 3, kind: "terminal" })],
        paneMessages: { "3": [message({ id: "existing" })] },
      });
      renderActivity();

      fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
      fireEvent.click(screen.getByRole("button", { name: "Send conversation message" }));
      expect(actions.sendTerminalConversationMessage).toHaveBeenCalledWith(3, "hello");

      // Writing to the pty succeeded; that proves nothing about what the
      // provider did with it, so nothing is claimed yet.
      expect(screen.queryByText(/No confirmation/)).toBeNull();
      expect(screen.getByText(/Waiting for the agent to record it/)).toBeTruthy();

      // The optimistic user message cannot confirm itself, including after
      // navigating away from this screen and coming back.
      cleanup();
      renderActivity();

      await act(async () => {
        vi.advanceTimersByTime(11_000);
      });

      expect(screen.getByText(/No confirmation that the agent recorded your last message/)).toBeTruthy();
      expect(
        screen.getByRole("button", { name: "Open raw terminal to check this message" }),
      ).toBeTruthy();
      fireEvent.click(screen.getByRole("button", { name: "Open raw terminal to check this message" }));
      expect(screen.getByText("Raw terminal pane 3")).toBeTruthy();
    } finally {
      vi.useRealTimers();
    }
  });

  it("stays quiet once the agent records the message", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      seedStore({
        paneConfigs: [pane({ pane_id: 3, kind: "terminal" })],
        paneMessages: { "3": [] },
      });
      renderActivity();

      fireEvent.change(screen.getByRole("textbox"), { target: { value: "hello" } });
      fireEvent.click(screen.getByRole("button", { name: "Send conversation message" }));

      // The store clears the pending id only on a transcript acknowledgement.
      act(() => {
        useStore.setState({
          pendingTerminalDeliveries: [],
          paneMessages: {
            "3": [{
              id: "recorded",
              role: "user",
              content: "hello",
              timestamp: new Date(),
            }],
          },
        } as never);
      });

      await act(async () => {
        vi.advanceTimersByTime(11_000);
      });

      expect(screen.queryByText(/No confirmation/)).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps delivery warnings scoped to the session and restores the original draft without resending", () => {
    const entry = { id: "send-1", sessionId: "session-a", paneId: 3, text: "recover this", sentAt: Date.now() - 20_000 };
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 3, kind: "terminal" })],
      pendingTerminalDeliveries: [{ ...entry, id: "other-send", sessionId: "session-b" }],
    });
    renderActivity();
    expect(screen.queryByText(/No confirmation/)).toBeNull();
    act(() => useStore.setState({ pendingTerminalDeliveries: [entry] }));
    expect(screen.getByText(/No confirmation that the agent recorded your last message/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Restore draft" }));
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("recover this");
    expect(actions.sendTerminalConversationMessage).not.toHaveBeenCalled();
    expect(useStore.getState().pendingTerminalDeliveries).toEqual([]);
  });

  it("shows the server's reason for a refused message at once, and restores its draft", () => {
    const reason = "zoo-005 is not running this project. Open the project again to start it there.";
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 3, kind: "terminal" })],
      paneMessages: { "3": [] },
    });
    renderActivity();
    fireEvent.change(screen.getByRole("textbox"), { target: { value: "Run the suite." } });
    fireEvent.click(screen.getByRole("button", { name: "Send conversation message" }));
    const ws = useStore.getState().ws as unknown as { send: Mock };
    const input = ws.send.mock.calls
      .map(([raw]) => JSON.parse(String(raw)) as Record<string, unknown>)
      .find((frame) => frame.type === "terminal_conversation_input");
    expect(input?.client_msg_id).toBeTruthy();

    // The server refuses it for the tab's machine; the Error frame toasts.
    act(() => handleServerMessage({
      type: "mutation_ack",
      request_id: input!.client_msg_id,
      session_id: "session-a",
      pane_id: 3,
      mutation: "input",
      accepted: false,
      error: reason,
    }, useStore.setState, useStore.getState));

    // Its outcome is known: neither waiting nor unconfirmed.
    expect(screen.getByText(`Your message was not delivered: ${reason}`)).toBeTruthy();
    expect(screen.queryByText(/Waiting for the agent to record it/)).toBeNull();
    expect(screen.queryByText(/No confirmation/)).toBeNull();
    // The conversation says so on the send itself.
    expect(screen.getByText(`Not delivered: ${reason}`)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Restore draft" }));
    expect((screen.getByRole("textbox") as HTMLTextAreaElement).value).toBe("Run the suite.");
    expect(actions.sendTerminalConversationMessage).toHaveBeenCalledTimes(1);
    expect(useStore.getState().pendingTerminalDeliveries).toEqual([]);
  });

  it("keeps the composer for composing, with the occasional actions behind one control", () => {
    seedStore({
      paneConfigs: [pane({ pane_id: 3 })],
      negotiatedCapabilities: new Set(["pane_work_summary_v1"]),
    });
    renderActivity();

    // Not duplicated next to Send — that row is for writing and sending.
    expect(screen.queryByRole("button", { name: "Open raw terminal" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Open work summary" })).toBeNull();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    expect(screen.getByRole("button", { name: "Open raw terminal" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open work summary" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Manage project" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Reboot this pane" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Close this pane" })).toBeTruthy();
  });

  it("opens an offline project from its pane actions on the matching host", () => {
    const actions = seedStore({
      sessions: [{
        id: "session-a",
        projectId: "project-a",
        workingDir: "/workspace/alpha",
        hostname: "builder-b",
        status: "offline",
        isActive: false,
      }],
      isAttached: false,
      machines: [
        {
          machine: { machineId: "machine-a", hostname: "builder-a", os: "linux", arch: "x86_64" },
          projects: [{ projectId: "project-a", path: "/workspace/alpha", isRunning: false }],
        },
        {
          machine: { machineId: "machine-b", hostname: "builder-b", os: "linux", arch: "x86_64" },
          projects: [{ projectId: "project-a", path: "/workspace/alpha/", isRunning: false }],
        },
      ],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open project" }));
    expect(actions.openProject).not.toHaveBeenCalled();

    // This server reports neither the roster's machines nor instances, so
    // the sheet says what the request does and names the machine it names.
    const dialog = screen.getByRole("dialog", { name: "Open alpha?" });
    expect(within(dialog).getByText("It starts on each online machine that has its tabs, or on builder-b when none has.")).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Open project" }));

    // One request for the whole project (`openProject` always sends
    // `all_instances: true`), naming the session's own host.
    expect(actions.openProject).toHaveBeenCalledTimes(1);
    expect(actions.openProject).toHaveBeenCalledWith("machine-b", "project-a");
    expect(screen.queryByRole("dialog", { name: "Open alpha?" })).toBeNull();
  });

  it("says nothing was sent when the Open could not leave the browser, and keeps nothing for later", () => {
    const openProject = vi.fn(() => false);
    seedStore({
      openProject,
      sessions: [{
        id: "session-a",
        projectId: "project-a",
        workingDir: "/workspace/alpha",
        hostname: "builder-a",
        status: "offline",
        isActive: false,
      }],
      isAttached: false,
      machines: [{
        machine: { machineId: "machine-a", hostname: "builder-a", os: "linux", arch: "x86_64" },
        projects: [{ projectId: "project-a", path: "/workspace/alpha", isRunning: false }],
      }],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open project" }));
    fireEvent.click(within(screen.getByRole("dialog", { name: "Open alpha?" })).getByRole("button", { name: "Open project" }));

    expect(openProject).toHaveBeenCalledTimes(1);
    expect(screen.getByText("Not connected to the server. Nothing was sent.")).toBeTruthy();
    expect(screen.queryByRole("dialog", { name: "Open alpha?" })).toBeNull();
  });

  it("shows the project's state in the header, from what runs on a server that records none", () => {
    seedStore();
    const view = render(<MobileSessionActivity connected onBack={vi.fn()} onReconnect={vi.fn()} />);
    expect(screen.getByTestId("project-open-state").textContent).toBe("Open");
    view.unmount();

    seedStore({
      sessions: [{
        id: "session-a",
        projectId: "project-a",
        workingDir: "/workspace/alpha",
        hostname: "builder",
        status: "offline",
        isActive: false,
      }],
      isAttached: false,
    });
    renderActivity();
    // Not the session's raw status word.
    expect(screen.getByTestId("project-open-state").textContent).toBe("Closed");
  });

  it("does not offer Open project while the project is running", () => {
    seedStore();
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    expect(screen.queryByRole("button", { name: "Open project" })).toBeNull();
    expect(screen.queryByRole("button", { name: /keep/i })).toBeNull();
    expect(screen.queryByRole("button", { name: "Open project again" })).toBeNull();
  });

  it("confirms before rebooting, and says the conversation survives", () => {
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 3 }), pane({ pane_id: 4, label: "Reviewer" })],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Reboot this pane" }));
    expect(actions.rebootPane).not.toHaveBeenCalled();

    // Rebooting looks destructive; what makes it safe is that the respawn is
    // on the same session, and the dialog has to say so.
    const dialog = screen.getByRole("dialog", { name: /Reboot/ });
    expect(within(dialog).getByText(/same session/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Reboot pane" }));

    expect(actions.rebootPane).toHaveBeenCalledWith(3);
    expect(actions.removePane).not.toHaveBeenCalled();
  });

  it("sends nothing when a reboot is dismissed", () => {
    const actions = seedStore({ paneConfigs: [pane({ pane_id: 3 })] });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Reboot this pane" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(actions.rebootPane).not.toHaveBeenCalled();
  });

  it("confirms before closing a pane, then closes the selected one", () => {
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 3 }), pane({ pane_id: 4, label: "Reviewer" })],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Close this pane" }));
    expect(actions.removePane).not.toHaveBeenCalled();

    fireEvent.click(screen.getByRole("button", { name: "Close pane" }));
    expect(actions.removePane).toHaveBeenCalledWith(3, undefined);
  });

  it("sends nothing when closing is dismissed", () => {
    const actions = seedStore({ paneConfigs: [pane({ pane_id: 3 })] });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Close this pane" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));

    expect(actions.removePane).not.toHaveBeenCalled();
  });

  it("offers the worktree choices rather than discarding that work silently", () => {
    const actions = seedStore({
      paneConfigs: [pane({ pane_id: 3, worktree_path: "/w/apas-pane-3" })],
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Close this pane" }));

    // A plain confirm would throw the branch away with no way to say otherwise.
    expect(screen.queryByRole("button", { name: "Close pane" })).toBeNull();
    expect(screen.getByText(/Keep the branch, remove the pane/)).toBeTruthy();
    fireEvent.click(screen.getByText(/Merge into the branch, then remove/));

    expect(actions.removePane).toHaveBeenCalledWith(3, "merge_and_remove");
  });

  it("keeps back and reconnect available, and no longer navigates to account settings", () => {
    const props = renderActivity({ connected: false });

    fireEvent.click(screen.getByRole("button", { name: "Back to coding sessions" }));
    expect(props.onBack).toHaveBeenCalledTimes(1);
    fireEvent.click(screen.getByText(/tap to reconnect/));
    expect(props.onReconnect).toHaveBeenCalledTimes(1);
    // Account leaves the session entirely; the home screen has it.
    expect(screen.queryByRole("button", { name: "Account" })).toBeNull();
  });

  it("opens pane-scoped summaries and sends exact refresh and retry requests", async () => {
    const failedStart = "2026-08-11T00:00:00Z";
    const actions = seedStore({
      negotiatedCapabilities: new Set(["pane_work_summary_v1"]),
      paneWorkSummaries: {
        [paneWorkSummaryKey("session-a", 3)]: {
          availability: "available",
          loading: false,
          summaries: [
            summary(),
            summary({
              windowStart: failedStart,
              windowEnd: "2026-08-11T03:00:00Z",
              status: "failed",
              summary: undefined,
              sourceDigest: "failed-3",
              error: "Provider quota exceeded",
            }),
          ],
        },
      },
    });
    renderActivity();

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open work summary" }));
    expect(await screen.findByRole("dialog", { name: "Work summaries for Codex 3" })).toBeTruthy();
    expect(actions.listPaneWorkSummaries).toHaveBeenCalledWith("session-a", 3, true);
    expect(screen.getByText(/Implemented the selected pane workflow/)).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Refresh" }));
    expect(actions.refreshPaneWorkSummary).toHaveBeenCalledWith("session-a", 3);
    fireEvent.click(screen.getByRole("button", { name: "Retry" }));
    expect(actions.refreshPaneWorkSummary).toHaveBeenCalledWith("session-a", 3, failedStart);
  });

  it("switches summary panes atomically without sibling content", async () => {
    const actions = seedStore({
      negotiatedCapabilities: new Set(["pane_work_summary_v1"]),
      paneConfigs: [
        pane({ pane_id: 3, label: "Codex 3" }),
        pane({ pane_id: 4, label: "Claude 4", provider: "claude" }),
      ],
      paneMessages: { "3": [], "4": [] },
      paneWorkSummaries: {
        [paneWorkSummaryKey("session-a", 3)]: {
          availability: "available",
          loading: false,
          summaries: [summary({ summary: "Only summary three" })],
        },
        [paneWorkSummaryKey("session-a", 4)]: {
          availability: "available",
          loading: false,
          summaries: [summary({ paneId: 4, summary: "Only summary four", sourceDigest: "digest-4" })],
        },
      },
    });
    renderActivity();
    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open work summary" }));
    expect(await screen.findByText("Only summary three")).toBeTruthy();

    fireEvent.click(within(screen.getByRole("dialog", { name: "Work summaries for Codex 3" })).getByRole("button", { name: "Claude 4" }));
    expect(await screen.findByText("Only summary four")).toBeTruthy();
    expect(screen.queryByText("Only summary three")).toBeNull();
    expect(actions.listPaneWorkSummaries).toHaveBeenLastCalledWith("session-a", 4, true);
  });

  it("keeps the mounted conversation and its scroll position while summaries open", () => {
    seedStore({ negotiatedCapabilities: new Set(["pane_work_summary_v1"]) });
    renderActivity();
    const conversation = screen.getByRole("log", { name: "Conversation activity" }) as HTMLDivElement;
    conversation.scrollTop = 123;
    fireEvent.scroll(conversation);

    fireEvent.click(screen.getByRole("button", { name: "More actions" }));
    fireEvent.click(screen.getByRole("button", { name: "Open work summary" }));
    fireEvent.click(screen.getByRole("button", { name: "Close work summary" }));

    const restored = screen.getByRole("log", { name: "Conversation activity" }) as HTMLDivElement;
    expect(restored).toBe(conversation);
    expect(restored.scrollTop).toBe(123);
  });

  it("does not offer summaries when the server did not negotiate support", () => {
    seedStore({ negotiatedCapabilities: new Set() });
    renderActivity();
    expect(screen.queryByRole("button", { name: "Summary" })).toBeNull();
  });
});
