"use client";

import dynamic from "next/dynamic";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  ChevronDown,
  ChevronRight,
  ChevronUp,
  FolderOpen,
  History,
  LoaderCircle,
  MoreVertical,
  Pencil,
  Plus,
  Repeat,
  RotateCcw,
  RotateCw,
  Settings2,
  Trash2,
  Send,
  SquareTerminal,
  Wifi,
  WifiOff,
  X,
} from "lucide-react";
import type { AutopilotSpec } from "@apas/protocol";
import { AutopilotIterationMarker } from "@/components/chat/AutopilotIterationMarker";
import { AutopilotStartDialog } from "@/components/tabs/AutopilotStartDialog";
import { LoopPromptDialog } from "@/components/tabs/LoopPromptDialog";
import { LOOP_PROMPT_ACTION_LABEL, LOOP_PROMPT_OFFLINE_TEXT, paneCanHaveLoopPrompt } from "@/lib/loopPrompt";
import { AutopilotRequestNotices } from "@/components/tabs/AutopilotStatus";
import { CodexInstancePicker } from "@/components/codex/CodexInstancePicker";
import { CodexInstancesDialog } from "@/components/codex/CodexInstancesPanel";
import { CodexTabLoginNotice, useCodexTabExits, useCodexTabLoginName } from "@/components/tabs/CodexTabLogin";
import { codexFirstLoginOffered, codexLoginStepNeeded } from "@/lib/codexInstances";
import { AskUserQuestionCard } from "@/components/tools/AskUserQuestionCard";
import { ProjectWorkersWorkspace } from "@/components/workers/ProjectWorkersWorkspace";
import { ConversationMarkdown } from "@/components/chat/ConversationMarkdown";
import { OverviewEmpty, OverviewSection, overviewCard, overviewMuted } from "@/components/overview/OverviewElements";
import { readSelectedPane, writeSelectedPane } from "@/lib/mobileSelectedPane";
import { isOmpQuestionInput, ompQuestionKey, parseOmpQuestionResult } from "@/lib/ompQuestions";
import { resolveMachineProjectTarget } from "@/lib/machineProjectTarget";
import {
  buildProjectOpenModel,
  NOTHING_SENT_TEXT,
  openStateNegotiated,
  selectProjectOpenReport,
  type ProjectOpenAction,
} from "@/lib/projectOpenState";
import {
  refusedDeliveries,
  unconfirmedDeliveries,
} from "@/lib/terminalDelivery";
import { instancesNegotiated, primaryInstance, selectSessionInstances } from "@/lib/projectInstances";
import { buildMachineChoices, providerOfferOn, sessionCanCloneJoin, type MachineChoice, type ProviderOffer } from "@/lib/machineChoice";
import {
  cloneHereCopy,
  cloneInstanceName,
  describeTabHosts,
  forgetMachineTabsCopy,
  groupMachineChoices,
  machineChoiceDetail,
  projectHostLabel,
  sessionIsOwned,
  tabHostStateLabel,
  tabNotRunningLabel,
  type ConfirmationCopy,
  type TabHost,
} from "@/lib/tabHosts";
import { AddPaneLaunches } from "@/components/tabs/AddPaneLaunches";
import {
  autopilotActionRequest,
  autopilotControlModel,
  autopilotMarkerLabel,
  autopilotRequestsOfSession,
  autopilotStartInFlight,
  AUTOPILOT_ITERATION_TOOL_NAME,
  AUTOPILOT_PROJECT_NOT_RUNNING_TEXT,
  closeTabAutopilotNote,
  paneAutopilotKey,
  paneCanHaveAutopilot,
  parseAutopilotIterationMarker,
  rebootAgentAutopilotNote,
  type AutopilotListStatus,
  type AutopilotRequestKind,
} from "@/lib/autopilot";
import { useAutopilotNegotiated, useSessionAutopilotStatuses } from "@/lib/useAutopilot";
import {
  MobileAutopilotActions,
  MobileAutopilotDetailsSheet,
  MobileAutopilotNotice,
  MobileAutopilotStopSheet,
  MobileAutopilotTerminalNotice,
} from "./MobileAutopilot";
import { MobileActivityLog } from "./MobileActivityLog";
import { MobileProjectManageSheet } from "./MobileProjectManageSheet";
import { MobilePaneWorkSummarySheet } from "./MobilePaneWorkSummarySheet";
import { MobileTerminalKeyBar } from "./MobileTerminalKeyBar";
import {
  canonicalDeepseekModel,
  DEEPSEEK_FLASH_MODEL,
  isRetiredPiProvider,
  isRetiredProviderModel,
  PI_RETIRED_MESSAGE,
} from "@/lib/providerOptions";
import {
  paneKey,
  useStore,
  type Message,
  type PaneCleanupAction,
  type PaneConfig,
  type PaneKind,
  type Provider,
} from "@/lib/store";
import { PANE_STATUS_PENDING_ANSWER, paneIsAwaitingAnswerStatus } from "@/lib/paneStatus";

const TerminalPane = dynamic(
  () => import("@/components/tabs/TerminalPane").then((module) => module.TerminalPane),
  {
    ssr: false,
    loading: () => <div className="flex-1 bg-[#0a0a0a] p-4 font-mono text-xs text-neutral-500">Loading terminal…</div>,
  },
);

const MAIN_PANE_ID = 0;
const INITIAL_ACTIVITY_LIMIT = 80;

interface ActivityItem {
  key: string;
  message: Message;
  paneId: number;
}

interface LaunchOption {
  key: string;
  kind: PaneKind;
  provider: Provider;
  model?: string;
  label: string;
}

export interface MobileSessionActivityProps {
  connected: boolean;
  onBack: () => void;
  onReconnect: () => void;
}

/** How the pane-actions sheet and its confirmation name the project's Open:
 *  "Open project", or "Open project again" while a connected machine is not
 *  following an open project. Both send the same request. */
function openProjectActionLabel(action: ProjectOpenAction | undefined): string {
  return action?.kind === "open_again" ? "Open project again" : "Open project";
}

function displayProjectName(workingDir?: string, gitRemote?: string): string {
  return gitRemote?.split("/").pop()
    || workingDir?.replace(/\/$/, "").split("/").pop()
    || "Coding session";
}

/**
 * Why a tab is history only: a legacy bot, or a tab whose provider is retired
 * (a saved Pi tab). Such a tab has no agent, so nothing may be sent to it and
 * its cards cannot be answered.
 */
function readOnlyTabReason(pane?: PaneConfig | null): string | undefined {
  if (!pane) return undefined;
  if (pane.mode === "deadloop") return "Legacy bot history is read-only.";
  if (isRetiredPiProvider(pane.provider)) return `${PI_RETIRED_MESSAGE} This tab is read-only.`;
  if (isRetiredProviderModel(pane.provider, pane.model)) {
    return "This pane uses a retired provider and is read-only.";
  }
  return undefined;
}

function paneLabel(pane: PaneConfig): string {
  return pane.label?.trim() || `${pane.kind === "terminal" ? "Terminal" : "Pane"} ${pane.pane_id}`;
}

/**
 * One tab's row on the phone's Overview: the colour of its dot and the quiet
 * line under its name. The line says what the tab is doing, or that its
 * machine is not running the project; then its machine where the project
 * spans machines; then its autopilot. The colours are the desktop Overview
 * card's: blue Working, amber Pending answer, gray otherwise.
 */
function overviewTabRow(
  pane: PaneConfig,
  status: string | null | undefined,
  host: TabHost | undefined,
  autopilot: AutopilotListStatus["kind"] | undefined,
  projectRunning = true,
): { dot: string; detail: string } {
  const gray = "bg-gray-300 dark:bg-gray-600";
  if (pane.mode === "deadloop") return { dot: gray, detail: "Earlier bot · Read-only" };
  // A project nothing runs, with nothing known per tab, reads "Not running"
  // as on the desktop Overview and the sidebar's dots, not "Idle".
  const notRunning = tabNotRunningLabel(host, projectRunning);
  const state = notRunning
    ? { dot: gray, text: notRunning }
    : paneIsAwaitingAnswerStatus(status)
      ? { dot: "bg-amber-500", text: PANE_STATUS_PENDING_ANSWER }
      : status
        ? { dot: "bg-blue-500 animate-pulse", text: "Working" }
        : { dot: gray, text: "Idle" };
  const machine = host?.badge && host.state === "running" ? host.hostname : undefined;
  const mark = autopilot ? autopilotMarkerLabel(autopilot) : null;
  return {
    dot: state.dot,
    detail: [state.text, machine, mark ? `${mark[0].toUpperCase()}${mark.slice(1)}` : undefined].filter(Boolean).join(" · "),
  };
}

function eventLabel(message: Message): string | null {
  const output = message.outputType;
  if (message.role === "user") return null;
  if (!output || output.type === "text" || output.type === "code") return message.role === "system" ? "system" : null;
  if (output.type === "approval_request") return "approval";
  if (output.type === "tool_use") return output.tool === "AskUserQuestion" ? "question" : "tool";
  if (output.type === "tool_result") return output.success ? "tool result" : "error";
  return output.type.replaceAll("_", " ");
}

function isRoutineSystemUpdate(message: Message): boolean {
  // Provider result envelopes only carry end-of-turn bookkeeping such as
  // subtype, cost, and duration. They are useful to accounting/debug views,
  // but rendering one as "Session update" after every Claude turn adds no
  // conversational information on mobile.
  return message.role === "system" && message.outputType?.type === "system";
}

function eventTitle(message: Message): string {
  const output = message.outputType;
  if (output?.type === "approval_request") return `${output.tool} requires permission`;
  if (output?.type === "tool_use") return output.tool === "AskUserQuestion" ? "Agent question" : `Using ${output.tool}`;
  if (output?.type === "tool_result") return `${output.tool} ${output.success ? "finished" : "failed"}`;
  if (output?.type === "error") return message.content.trim().split("\n")[0] || "Session error";
  if (message.role === "user") return message.content.trim() || "Instruction sent";
  if (message.role === "system") return "Session update";
  return message.content.trim().split("\n")[0] || "Agent activity";
}

function eventDetail(message: Message): string {
  const output = message.outputType;
  if (output?.type === "tool_use") {
    try {
      return JSON.stringify(output.input, null, 2);
    } catch {
      return String(output.input);
    }
  }
  if (output?.type === "approval_request") return output.description;
  return message.content;
}

function eventTone(message: Message, answeredQuestions: Map<string, Record<string, string>>, nativeResolved: boolean): string {
  const output = message.outputType;
  const unansweredQuestion = output?.type === "tool_use"
    && output.tool === "AskUserQuestion"
    && Boolean(output.toolUseId)
    && !nativeResolved
    && !answeredQuestions.has(output.toolUseId!);
  if (output?.type === "approval_request" || unansweredQuestion) {
    return "border-amber-400 dark:border-amber-700";
  }
  if (output?.type === "error" || (output?.type === "tool_result" && !output.success)) {
    return "border-red-400 dark:border-red-800";
  }
  if (message.role === "user") {
    return message.deliveryError
      ? "border-red-400 dark:border-red-800"
      : "border-[#c8c1ff] dark:border-[#665cc7]";
  }
  return "border-[#dedee7] dark:border-[#383842]";
}

function eventSurface(message: Message): string {
  return message.role === "user"
    ? "ml-10 bg-[#eeecff] shadow-none dark:bg-[#292452]"
    : "bg-white shadow-sm dark:bg-[#1b1b21]";
}

function parseLaunchProfile(key: string): LaunchOption | null {
  const [rawKind, frontend, backend, ...modelParts] = key.split(":");
  if (rawKind !== "agent" && rawKind !== "terminal") return null;
  // Terminal panes always run the frontend binary (DeepSeek has no TUI);
  // the deepseek backend is carried as the pane model instead. Agent panes
  // keep the legacy direct Deepseek provider mapping.
  const provider = (
    backend === "deepseek" && rawKind !== "terminal" ? "deepseek" : frontend
  ) as Provider;
  // Pi was retired: a policy stored while it was offered may still list its
  // profile, and it must not come back as a launch option.
  if (!["claude", "codex", "deepseek", "opencode", "antigravity", "omp", "cursor-agent"].includes(provider)) return null;
  const rawModel = modelParts.join(":");
  const model = rawModel && rawModel !== "default" ? rawModel : undefined;
  const deepseekModel = canonicalDeepseekModel(model);
  const providerLabel = deepseekModel === DEEPSEEK_FLASH_MODEL
    ? "DeepSeek 4.1 Flash"
    : provider === "cursor-agent"
        ? "Cursor"
        : provider === "opencode"
          ? "OpenCode"
          : provider === "omp"
            ? "OMP"
            : provider.charAt(0).toUpperCase() + provider.slice(1);
  return {
    key,
    kind: rawKind,
    provider,
    model,
    label: `${providerLabel}${rawKind === "terminal" ? " terminal" : " agent"}`,
  };
}

function MobileEventCard({
  item,
  expanded,
  onToggle,
  answeredQuestions,
  onApprove,
  onReject,
  disabledReason,
}: {
  item: ActivityItem;
  expanded: boolean;
  onToggle: () => void;
  answeredQuestions: Map<string, Record<string, string>>;
  onApprove: (toolCallId: string) => void;
  onReject: (toolCallId: string) => void;
  /** Why the card's pane cannot take answers now: its machine is not running
   *  the project, or this viewer may not use it. The server would only
   *  refuse an answer, so its decisions are disabled with the reason. */
  disabledReason?: string;
}) {
  const { message } = item;
  const output = message.outputType;
  const nativeState = useStore((state) => message.sessionId && message.paneId !== undefined &&
    output?.type === "tool_use" && output.toolUseId && isOmpQuestionInput(output.input)
    ? state.ompQuestions.get(ompQuestionKey(message.sessionId, message.paneId, output.toolUseId)) : undefined);
  // An autopilot iteration is stored as a tool-use block, but it is neither a
  // tool call nor a message from the person: it is the line that says where
  // an iteration starts. A block this page cannot read stays a tool card, as
  // it is on a client that does not know the name.
  const iteration = output?.type === "tool_use" && output.tool === AUTOPILOT_ITERATION_TOOL_NAME
    ? parseAutopilotIterationMarker(output.input)
    : null;
  if (iteration) return <AutopilotIterationMarker marker={iteration} timestamp={message.timestamp} />;
  const detail = eventDetail(message);
  const label = eventLabel(message);
  const expandable = detail.length > 180 || detail.includes("\n") || output?.type === "tool_use";

  // Show table replies in full; a three-line preview can hide every data row.
  const tableReply = message.role === "assistant" && (!output || output.type === "text")
    && /^ *\|?(?:[ \t]*:?-+:?[ \t]*\|)+[ \t]*(?::?-+:?)?[ \t]*$/m.test(detail);
  if (tableReply) {
    return (
      <article data-message-role={message.role} className={`min-w-0 rounded-2xl border p-3.5 ${eventSurface(message)} ${eventTone(message, answeredQuestions, false)}`}>
        <div className="prose prose-sm max-w-full break-words dark:prose-invert">
          <ConversationMarkdown content={detail} />
        </div>
        <time dateTime={message.timestamp.toISOString()} className="mt-2 block text-xs text-[#686873] dark:text-[#aaaab6]">
          {message.timestamp.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}
        </time>
      </article>
    );
  }
  return (
    <article data-message-role={message.role} className={`rounded-2xl border p-3.5 ${eventSurface(message)} ${eventTone(message, answeredQuestions, !!nativeState?.result)}`}>
      <button
        type="button"
        aria-expanded={expandable ? expanded : undefined}
        onClick={() => expandable && onToggle()}
        className="w-full min-w-0 text-left"
      >
        {label && (
          <div className="mb-2.5 flex items-center">
            <span className="shrink-0 rounded-full bg-[#efeff5] px-2.5 py-1 text-xs font-extrabold uppercase tracking-wide text-[#686873] dark:bg-[#25252d] dark:text-[#aaaab6]">
              {label}
            </span>
          </div>
        )}
        <div data-message-line className="flex items-start gap-2">
          <p className={`min-w-0 flex-1 whitespace-pre-wrap break-words text-base leading-6 ${message.role === "user" ? "font-medium" : "font-semibold"} ${expanded ? "" : "line-clamp-3"}`}>
            {eventTitle(message)}
            <time dateTime={message.timestamp.toISOString()} className="ml-2 inline-block whitespace-nowrap text-xs font-normal leading-none text-[#686873] dark:text-[#aaaab6]">
              {message.timestamp.toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}
            </time>
          </p>
          {expandable && (expanded ? <ChevronUp className="mt-0.5 h-4 w-4 shrink-0 text-[#686873]" /> : <ChevronDown className="mt-0.5 h-4 w-4 shrink-0 text-[#686873]" />)}
        </div>
      </button>

      {message.role === "user" && message.deliveryError && (
        // The server refused this send: say so on the send itself, which
        // keeps its text to recover.
        <p role="status" className="mt-2 flex items-start gap-1.5 text-sm text-red-700 dark:text-red-300">
          <AlertTriangle aria-hidden="true" className="mt-0.5 h-4 w-4 shrink-0" />
          <span className="min-w-0 break-words">Not delivered: {message.deliveryError}</span>
        </p>
      )}

      {expanded && message.role !== "user" && output?.type !== "approval_request" && !(output?.type === "tool_use" && output.tool === "AskUserQuestion") && (
        <pre className="mt-3 box-border w-full min-w-0 max-w-full overflow-auto whitespace-pre-wrap break-words rounded-xl bg-[#efeff5] p-3 text-sm font-normal leading-6 text-[#45454f] dark:bg-[#111115] dark:text-[#c7c7d1]">{detail}</pre>
      )}

      {output?.type === "approval_request" && (
        <div className="mt-3 border-t border-amber-200 pt-3 dark:border-amber-900">
          <p className="mb-3 text-sm text-[#686873] dark:text-[#aaaab6]">{output.description}</p>
          {disabledReason && <p role="status" className="mb-3 text-sm text-amber-800 dark:text-amber-200">{disabledReason}</p>}
          <div className="flex gap-2">
            <button type="button" disabled={Boolean(disabledReason)} title={disabledReason} onClick={() => onReject(output.toolCallId)} className="flex-1 rounded-xl border border-red-300 px-3 py-2 text-sm font-bold text-red-600 disabled:opacity-40 dark:border-red-900 dark:text-red-300">Reject</button>
            <button type="button" disabled={Boolean(disabledReason)} title={disabledReason} onClick={() => onApprove(output.toolCallId)} className="flex-1 rounded-xl bg-emerald-600 px-3 py-2 text-sm font-bold text-white disabled:opacity-40">Approve</button>
          </div>
        </div>
      )}
      {output?.type === "tool_use" && output.tool === "AskUserQuestion" && (
        <AskUserQuestionCard key={JSON.stringify([message.sessionId, message.paneId, output.toolUseId])} toolUseId={output.toolUseId} input={output.input} sessionId={message.sessionId} paneId={message.paneId} disabledReason={disabledReason} />
      )}
    </article>
  );
}

export function MobileSessionActivity({ connected, onBack, onReconnect }: MobileSessionActivityProps) {
  const sessionId = useStore((state) => state.sessionId);
  const accountId = useStore((state) => state.userId);
  const sessions = useStore((state) => state.sessions);
  const paneConfigs = useStore((state) => state.paneConfigs);
  const removePane = useStore((state) => state.removePane);
  const rebootPane = useStore((state) => state.rebootPane);
  const updatePaneLabel = useStore((state) => state.updatePaneLabel);
  const messages = useStore((state) => state.messages);
  const paneMessages = useStore((state) => state.paneMessages);
  const paneStatuses = useStore((state) => state.paneStatuses);
  const paneHasMore = useStore((state) => state.paneHasMore);
  const isAttached = useStore((state) => state.isAttached);
  const answeredQuestions = useStore((state) => state.answeredQuestions);
  const planReviewPending = useStore((state) => state.planReviewPending);
  const projectPolicies = useStore((state) => state.projectPolicies);
  const machines = useStore((state) => state.machines);
  const loadSessionActivity = useStore((state) => state.loadSessionActivity);
  const loadPaneMessagesIfNeeded = useStore((state) => state.loadPaneMessagesIfNeeded);
  const loadMoreMessages = useStore((state) => state.loadMoreMessages);
  const sendMessageToPane = useStore((state) => state.sendMessageToPane);
  const sendTerminalConversationMessage = useStore((state) => state.sendTerminalConversationMessage);
  const approve = useStore((state) => state.approve);
  const reject = useStore((state) => state.reject);
  const answerPlanReview = useStore((state) => state.answerPlanReview);
  const addPane = useStore((state) => state.addPane);
  const cloneAndAddPane = useStore((state) => state.cloneAndAddPane);
  const dismissAddPaneRequest = useStore((state) => state.dismissAddPaneRequest);
  const forgetMachinePanes = useStore((state) => state.forgetMachinePanes);
  const addPaneRequests = useStore((state) => state.addPaneRequests);
  const instances = useStore((state) => selectSessionInstances(state, state.sessionId));
  const instancesSupported = useStore(instancesNegotiated);
  const openProject = useStore((state) => state.openProject);
  const openStateSupported = useStore(openStateNegotiated);
  const paneListReceived = useStore((state) => state.paneListReceived);
  const summarySupported = useStore((state) => state.negotiatedCapabilities.has("pane_work_summary_v1"));
  // Autopilot of the project's OMP terminal tabs. On a server without it,
  // nothing about it is shown at all.
  const autopilotNegotiated = useAutopilotNegotiated();
  const paneAutopilot = useStore((state) => state.paneAutopilot);
  const autopilotRequests = useStore((state) => state.autopilotRequests);
  const controlPaneAutopilot = useStore((state) => state.controlPaneAutopilot);
  const dismissAutopilotRequest = useStore((state) => state.dismissAutopilotRequest);

  const [selectedPaneId, setSelectedPaneId] = useState<number | null>(null);
  const [followUp, setFollowUp] = useState("");
  const [actionError, setActionError] = useState<string | null>(null);
  const [activityWindows, setActivityWindows] = useState<Record<string, { limit: number; first?: string }>>({});
  const [expandedMessages, setExpandedMessages] = useState<Set<string>>(new Set());
  const [terminalPaneId, setTerminalPaneId] = useState<number | null>(null);
  const [mountedTerminal, setMountedTerminal] = useState<{ sessionId: string; paneId: number } | null>(null);
  const [newPaneOpen, setNewPaneOpen] = useState(false);
  const [summaryOpen, setSummaryOpen] = useState(false);
  const [manageOpen, setManageOpen] = useState(false);
  const [moreOpen, setMoreOpen] = useState(false);
  const [renameTarget, setRenameTarget] = useState<PaneConfig | null>(null);
  const [renameDraft, setRenameDraft] = useState("");
  const [closeTarget, setCloseTarget] = useState<PaneConfig | null>(null);
  const [rebootTarget, setRebootTarget] = useState<PaneConfig | null>(null);
  // The Open the person is asked to confirm, as it read when they chose it,
  // with the machine and project its request names.
  const [openProjectConfirm, setOpenProjectConfirm] = useState<{
    action: ProjectOpenAction;
    request: { machineId: string; projectId: string };
  } | null>(null);
  // The new-agent sheet's machine step, and the two confirmations that act on
  // a machine rather than a pane.
  const [machineKey, setMachineKey] = useState<string | null>(null);
  const [cloneTarget, setCloneTarget] = useState<{ choice: MachineChoice; option: LaunchOption; codexInstance?: string; copy: ConfirmationCopy } | null>(null);
  // The new-agent sheet's Codex login step: the machine whose logins are
  // being chosen from, kept while the step is open, since a login means
  // something on one machine only. And the first login being added from it.
  const [loginStep, setLoginStep] = useState<{ machineId: string; hostname: string; option: LaunchOption } | null>(null);
  const [addingLogin, setAddingLogin] = useState<{ machineId: string; hostname: string } | null>(null);
  const loginStepRef = useRef<HTMLDivElement | null>(null);
  // The provider that was tapped is gone with the list it stood in.
  useEffect(() => { if (loginStep) loginStepRef.current?.focus(); }, [loginStep]);
  const [forgetTarget, setForgetTarget] = useState<{ machineId: string; hostname: string; copy: ConfirmationCopy } | null>(null);
  // The autopilot sheet that is open, and the tab it was opened for.
  const [autopilotSheet, setAutopilotSheet] = useState<{ kind: "start" | "stop" | "details"; paneId: number } | null>(null);
  // The tab the loop prompt sheet was opened for.
  const [loopPromptSheetPaneId, setLoopPromptSheetPaneId] = useState<number | null>(null);
  // Messages written into the pty that the provider has not recorded back.
  const pendingDeliveries = useStore((state) => state.pendingTerminalDeliveries);
  const dismissTerminalDelivery = useStore((state) => state.dismissTerminalDelivery);
  const [deliveryNow, setDeliveryNow] = useState(() => Date.now());
  const selectedPaneSessionRef = useRef<string | null>(null);

  const session = sessions.find((item) => item.id === sessionId);
  const machineProjectTarget = useMemo(
    () => resolveMachineProjectTarget(session, machines),
    [machines, session],
  );
  const selectedPane = paneConfigs.find((pane) => pane.pane_id === selectedPaneId);
  const selectedStatus = selectedPaneId === null ? null : paneStatuses[paneKey(selectedPaneId)] || null;
  const selectedIsAwaitingAnswer = paneIsAwaitingAnswerStatus(selectedStatus);
  const sessionIsRunning = session?.isActive ?? isAttached;
  const renameTargetExists = renameTarget !== null
    && paneConfigs.some((pane) => pane.pane_id === renameTarget.pane_id);

  // The project's open state, as the desktop project view models it: the
  // state to show, the Open to offer with its confirmation, and the machines
  // that are not following. This screen offers no Close and no Delete. From
  // a server that records no state it is derived from what runs.
  const projectOpenReport = useStore((state) => selectProjectOpenReport(state, [session?.projectId, state.sessionId]));
  const sessionProjectName = session ? displayProjectName(session.workingDir, session.gitRemote) : undefined;
  const projectOpenModel = useMemo(() => buildProjectOpenModel({
    supported: openStateSupported,
    projectIds: [session?.projectId, sessionId],
    projectName: sessionProjectName,
    report: projectOpenReport,
    session: session ?? null,
    // Only a roster the server sent says which machines own tabs, and only
    // a server that reports instances says which of them run the project.
    panes: paneListReceived && instancesSupported ? paneConfigs : undefined,
    instances: instancesSupported ? instances : undefined,
    machines,
    target: machineProjectTarget,
    isOwner: sessionIsOwned(session),
  }), [
    instances,
    instancesSupported,
    machineProjectTarget,
    machines,
    openStateSupported,
    paneConfigs,
    paneListReceived,
    projectOpenReport,
    session,
    sessionId,
    sessionProjectName,
  ]);
  // Where each pane runs, and why one cannot be used: its machine is not
  // running the project, or this viewer may not use that machine. The same
  // rules the desktop tab bar applies, worded by the project's open state: a
  // closed project is said to be closed, and a machine with a known reason
  // for not running it is given that reason.
  const tabHosts = useMemo(() => describeTabHosts({
    panes: paneConfigs,
    instances,
    machines,
    instancesSupported,
    projectIds: [session?.projectId, sessionId].filter((id): id is string => Boolean(id)),
    isOwner: sessionIsOwned(session),
    project: projectOpenModel,
  }), [instances, instancesSupported, machines, paneConfigs, projectOpenModel, session, sessionId]);
  const selectedHost = selectedPaneId === null ? undefined : tabHosts.tabs.get(selectedPaneId);
  const selectedRefusal = selectedHost?.refusal;
  // A new agent on a machine that is not running the project opens the
  // project; the machine step names the other machines that start with it.
  const machineChoices = useMemo(() => buildMachineChoices({
    projectId: session?.projectId ?? sessionId ?? "",
    instances,
    machines,
    instancesSupported,
    canClone: sessionCanCloneJoin(session),
    selectedPane: selectedPane ?? null,
    fallbackMachineId: machineProjectTarget?.machineId,
    openStateSupported,
    projectMachines: projectOpenModel.machines,
    projectOpen: projectOpenModel.supported && projectOpenModel.state === "open",
  }), [instances, instancesSupported, machineProjectTarget?.machineId, machines, openStateSupported, projectOpenModel.machines, projectOpenModel.supported, projectOpenModel.state, selectedPane, session, sessionId]);
  // The user's pick, else the default (the selected pane's machine), derived
  // so a default that arrives while the sheet is open still counts. A pick
  // that disappears while the sheet is open (an instance detaches) is no pick.
  const selectedMachineKey = machineKey ?? machineChoices.defaultChoice?.key ?? null;
  const selectedMachine = machineChoices.showChoice
    ? machineChoices.choices.find((choice) => choice.key === selectedMachineKey && !choice.disabledReason)
    : undefined;
  const needsMachine = machineChoices.showChoice && !selectedMachine;
  // The machine that receives the agent: the pick, or the hidden step's
  // default. What a provider needs there is said on the provider, as on
  // desktop: a machine without OMP still takes a Claude agent.
  const targetMachine = selectedMachine ?? (machineChoices.showChoice ? undefined : machineChoices.defaultChoice);
  const targetMachineId = targetMachine?.machineId;
  // Codex has a login step where that machine keeps named logins. Everywhere
  // else choosing Codex creates the agent at once.
  const targetLogins = useStore((state) => targetMachineId ? state.codexInstances[targetMachineId] : undefined);
  const selectedLoginName = useCodexTabLoginName(selectedPane);
  // Only the raw terminal shows a tab's terminal here, so ask how the
  // selected tab's ended.
  const codexTabExits = useCodexTabExits(paneConfigs, selectedPaneId);
  const launches = useMemo(
    () => Object.values(addPaneRequests)
      .filter((request) => request.sessionId === sessionId)
      .sort((a, b) => a.startedAt - b.startedAt),
    [addPaneRequests, sessionId],
  );

  // The tabs with an autopilot to show: on, paused, or ended with a reason.
  const autopilotStatuses = useSessionAutopilotStatuses(sessionId, paneConfigs);
  const autopilotRequestList = useMemo(
    () => autopilotRequestsOfSession(autopilotRequests, sessionId),
    [autopilotRequests, sessionId],
  );
  // The selected tab, when autopilot applies to it: an interactive OMP
  // terminal tab, on a server that has autopilot. One model for the notice,
  // the tab's actions and the sheets, and the same one the desktop toolbar
  // uses, so a phone disables the same actions for the same reasons.
  const autopilotPane = autopilotNegotiated && sessionId && selectedPane && paneCanHaveAutopilot(selectedPane)
    ? selectedPane
    : undefined;
  const autopilotEntry = autopilotPane && sessionId
    ? paneAutopilot[paneAutopilotKey(sessionId, autopilotPane.pane_id)]
    : undefined;
  const autopilotHost = selectedHost?.hostname
    ?? autopilotPane?.hostname
    ?? primaryInstance(instances)?.hostname
    ?? session?.hostname;
  const autopilot = useMemo(() => autopilotPane
    ? autopilotControlModel({
        entry: autopilotEntry,
        hostname: autopilotHost,
        // Offline, or the tab's machine unreachable: every action is disabled
        // with the reason, and nothing is queued for later.
        connected,
        // A tab's own reason comes first. With nothing known per tab, a
        // project that is not running has no instance to ask either.
        tabRefusal: selectedRefusal ?? (sessionIsRunning ? undefined : AUTOPILOT_PROJECT_NOT_RUNNING_TEXT),
      })
    : null, [autopilotEntry, autopilotHost, autopilotPane, connected, selectedRefusal, sessionIsRunning]);
  const autopilotStartPending = Boolean(autopilotPane && sessionId
    && autopilotStartInFlight(autopilotRequests, sessionId, autopilotPane.pane_id));
  // A sheet goes with what it showed. Once the autopilot it was opened for is
  // gone, or another tab is selected, it closes, and does not come back open
  // by itself with the next autopilot.
  const autopilotSheetKind = autopilot
    && autopilotSheet
    && autopilotSheet.paneId === autopilotPane?.pane_id
    && (autopilotSheet.kind === "start"
      || (autopilotSheet.kind === "stop" ? autopilot.actions.includes("stop") : Boolean(autopilot.autopilot)))
    ? autopilotSheet.kind
    : null;
  useEffect(() => {
    if (autopilotSheet && !autopilotSheetKind) setAutopilotSheet(null);
  }, [autopilotSheet, autopilotSheetKind]);

  // The selected tab, when it offers the loop prompt instead of autopilot: a
  // Codex, Claude (or DeepSeek) or OpenCode terminal tab. Disabled for the
  // composer's reasons, in the same order as the desktop toolbar.
  const loopPromptPane = selectedPane && paneCanHaveLoopPrompt(selectedPane) ? selectedPane : undefined;
  const loopPromptDisabledReason = selectedRefusal
    ?? (sessionIsRunning ? undefined : AUTOPILOT_PROJECT_NOT_RUNNING_TEXT)
    ?? (connected ? undefined : LOOP_PROMPT_OFFLINE_TEXT);
  const loopPromptHost = selectedHost?.hostname
    ?? loopPromptPane?.hostname
    ?? primaryInstance(instances)?.hostname
    ?? session?.hostname;
  // The sheet belongs to the tab it was opened for: selecting another closes it.
  const loopPromptSheetOpen = loopPromptPane !== undefined && loopPromptSheetPaneId === loopPromptPane.pane_id;

  useEffect(() => {
    // A reconnect can reattach the same project after missing desktop turns.
    if (connected && sessionId) loadSessionActivity(sessionId);
  }, [connected, loadSessionActivity, sessionId]);

  useEffect(() => {
    if (!sessionId) return;
    const sameSession = selectedPaneSessionRef.current === sessionId;
    if (sameSession && selectedPaneId !== null && paneConfigs.some((pane) => pane.pane_id === selectedPaneId)) return;

    const rememberedPaneId = readSelectedPane(sessionId);
    const remembered = paneConfigs.find((pane) => pane.pane_id === rememberedPaneId);
    const preferred = remembered ?? paneConfigs.find((pane) => pane.kind !== "terminal") ?? paneConfigs[0];
    const nextPaneId = preferred?.pane_id ?? (messages.length > 0 ? MAIN_PANE_ID : null);
    selectedPaneSessionRef.current = sessionId;
    if (nextPaneId !== null) writeSelectedPane(sessionId, nextPaneId);
    if (selectedPaneId !== nextPaneId) setSelectedPaneId(nextPaneId);
  }, [messages.length, paneConfigs, selectedPaneId, sessionId]);

  useEffect(() => {
    if (selectedPaneId !== null) loadPaneMessagesIfNeeded(selectedPaneId);
  }, [loadPaneMessagesIfNeeded, selectedPaneId]);

  useEffect(() => {
    if (!renameTarget || renameTargetExists) return;
    setRenameTarget(null);
    setRenameDraft("");
  }, [renameTarget, renameTargetExists]);

  const activity = useMemo(() => {
    const items: ActivityItem[] = messages
      .filter((message) => !isRoutineSystemUpdate(message) && !(message.outputType?.type === "tool_result" && parseOmpQuestionResult(message.content)))
      .map((message) => ({ key: `0:${message.id}`, message, paneId: MAIN_PANE_ID }));
    for (const [rawPaneId, paneActivity] of Object.entries(paneMessages)) {
      const paneId = Number(rawPaneId);
      for (const message of paneActivity) {
        if (!isRoutineSystemUpdate(message) && !(message.outputType?.type === "tool_result" && parseOmpQuestionResult(message.content))) {
          items.push({ key: `${paneId}:${message.id}`, message, paneId });
        }
      }
    }
    items.sort((left, right) => left.message.timestamp.getTime() - right.message.timestamp.getTime());
    return items;
  }, [messages, paneMessages]);
  const selectedActivity = useMemo(
    () => selectedPaneId === null ? [] : activity.filter((item) => item.paneId === selectedPaneId),
    [activity, selectedPaneId],
  );
  const selectedPlanReviews = useMemo(
    () => selectedPaneId === null ? [] : planReviewPending.filter((plan) => plan.paneId === selectedPaneId),
    [planReviewPending, selectedPaneId],
  );
  const conversationKey = sessionId && selectedPaneId !== null ? `${sessionId}:${selectedPaneId}` : null;
  // Keep the same cards above a reader's scroll position, even if new
  // replies would have pushed them out of the latest 80 while away.
  const activityWindow = conversationKey ? activityWindows[conversationKey] : undefined;
  const activityLimit = activityWindow?.limit ?? INITIAL_ACTIVITY_LIMIT;
  const tailStart = Math.max(0, selectedActivity.length - activityLimit);
  const savedStart = activityWindow?.first ? selectedActivity.findIndex((item) => item.key === activityWindow.first) : -1;
  const visibleActivity = selectedActivity.slice(savedStart < 0 ? tailStart : Math.min(savedStart, tailStart));
  const followActivity = (followNewest: boolean) => {
    const first = followNewest ? undefined : visibleActivity[0]?.key;
    if (!conversationKey || first === activityWindow?.first) return;
    setActivityWindows((windows) => ({ ...windows, [conversationKey]: { limit: activityLimit, first } }));
  };
  const showEarlier = () => {
    if (!conversationKey) return;
    const limit = visibleActivity.length + INITIAL_ACTIVITY_LIMIT;
    const first = selectedActivity[Math.max(0, selectedActivity.length - limit)]?.key;
    setActivityWindows((windows) => ({ ...windows, [conversationKey]: { limit, first } }));
  };
  const toggleMessage = (key: string) => setExpandedMessages((current) => {
    const next = new Set(current);
    if (next.has(key)) next.delete(key);
    else next.add(key);
    return next;
  });

  const selectedDeliveries = useMemo(
    () => pendingDeliveries.filter((entry) => entry.sessionId === sessionId && entry.paneId === selectedPaneId),
    [pendingDeliveries, sessionId, selectedPaneId],
  );
  // A refused send's outcome is known; only the others wait on the transcript.
  const awaitingTranscript = pendingDeliveries.some((entry) => !entry.error);
  // Nothing else re-renders when the grace period simply elapses.
  useEffect(() => {
    if (!awaitingTranscript) return;
    const timer = window.setInterval(() => setDeliveryNow(Date.now()), 1_000);
    return () => window.clearInterval(timer);
  }, [awaitingTranscript]);
  const unconfirmed = useMemo(
    () => unconfirmedDeliveries(selectedDeliveries, deliveryNow),
    [selectedDeliveries, deliveryNow],
  );
  const refused = useMemo(() => refusedDeliveries(selectedDeliveries), [selectedDeliveries]);

  const openRawTerminal = () => {
    if (selectedPaneId === null || !sessionId) return;
    setMountedTerminal({ sessionId, paneId: selectedPaneId });
    setTerminalPaneId(selectedPaneId);
  };

  const launchOptions = useMemo(() => {
    if (!sessionId) return [];
    return (projectPolicies[sessionId]?.allowedLaunchProfiles ?? [])
      .flatMap((key) => {
        const parsed = parseLaunchProfile(key);
        return parsed?.kind === "terminal" ? [parsed] : [];
      });
  }, [projectPolicies, sessionId]);

  const closePane = (pane: PaneConfig, cleanup?: PaneCleanupAction) => {
    removePane(pane.pane_id, cleanup);
    setCloseTarget(null);
    if (pane.pane_id === selectedPaneId) {
      // Otherwise the screen keeps steering a pane that is going away.
      const remaining = paneConfigs.filter((candidate) => candidate.pane_id !== pane.pane_id);
      setSelectedPaneId(remaining.length > 0 ? remaining[0].pane_id : null);
    }
  };

  const selectPane = (paneId: number) => {
    if (sessionId) writeSelectedPane(sessionId, paneId);
    setSelectedPaneId(paneId);
    loadPaneMessagesIfNeeded(paneId);
  };

  const sendFollowUp = () => {
    if (selectedPaneId === null || !followUp.trim()) return;
    const sessionIsRunning = session?.isActive ?? isAttached;
    if (!connected || !sessionIsRunning) {
      setActionError("Reconnect to the active session before sending a message.");
      return;
    }
    if (selectedRefusal) {
      setActionError(selectedRefusal);
      return;
    }
    const readOnly = readOnlyTabReason(selectedPane);
    if (readOnly) {
      setActionError(readOnly);
      return;
    }
    if (selectedPane?.kind === "terminal") {
      const result = sendTerminalConversationMessage(selectedPaneId, followUp);
      if (!result.success) {
        setActionError(result.error || "The conversation message could not be sent.");
        return;
      }
      setFollowUp("");
      setActionError(null);
      return;
    }
    const result = sendMessageToPane(followUp.trim(), selectedPaneId);
    if (!result.success) {
      setActionError(result.error || "The instruction could not be sent.");
      return;
    }
    setFollowUp("");
    setActionError(null);
  };

  const openNewPane = () => {
    setMachineKey(null);
    setLoginStep(null);
    setAddingLogin(null);
    setNewPaneOpen(true);
  };

  const createPane = (option: LaunchOption, login?: { machineId: string; codexInstance: string | undefined }) => {
    // The machine step's pick, else the default (the selected pane's
    // machine). A hidden step's default is a running instance, and is still
    // sent so the pane cannot land elsewhere; a default that would start the
    // project is never hidden (`buildMachineChoices`). After the login step
    // it is the machine whose logins were shown, never another one.
    const target = login
      ? machineChoices.choices.find((choice) => choice.machineId === login.machineId && !choice.disabledReason)
      : selectedMachine ?? machineChoices.defaultChoice;
    if (login && !target) {
      setActionError(`${loginStep?.hostname ?? "The machine"} cannot take a new agent now. Nothing was created.`);
      setNewPaneOpen(false);
      return;
    }
    const unavailable = providerOfferOn(target, option.provider).disabledReason;
    if (unavailable) {
      // The list disables the provider and says why. The login step cannot.
      if (login) {
        setActionError(unavailable);
        setNewPaneOpen(false);
      }
      return;
    }
    if (target?.kind === "clone") {
      // Cloning onto a machine is confirmed on its own sheet first.
      const gitRemote = session?.gitRemote;
      setNewPaneOpen(false);
      if (!gitRemote) {
        setActionError("This project has no repository to clone.");
        return;
      }
      setCloneTarget({ choice: target, option, codexInstance: login?.codexInstance, copy: cloneHereCopy(target.hostname, gitRemote, target.alsoStarts, target.projectOpen) });
      return;
    }
    if (!target && machineChoices.showChoice) {
      setActionError("Choose where the new agent runs.");
      return;
    }
    const ordinal = paneConfigs.length + 1;
    const result = addPane(
      option.provider,
      "interactive",
      `${option.label} ${ordinal}`,
      undefined,
      option.model,
      false,
      undefined,
      false,
      option.kind,
      target?.machineId,
      login?.codexInstance,
    );
    if (!result.success) {
      setActionError(result.error || "The pane could not be created.");
      setNewPaneOpen(false);
      return;
    }
    setActionError(null);
    setNewPaneOpen(false);
  };

  const confirmClone = () => {
    if (!cloneTarget) return;
    const { choice, option, codexInstance } = cloneTarget;
    setCloneTarget(null);
    const gitRemote = session?.gitRemote;
    if (!choice.machineId || !gitRemote) {
      setActionError("This project has no repository to clone.");
      return;
    }
    const result = cloneAndAddPane(
      {
        machineId: choice.machineId,
        gitRemote,
        instanceName: cloneInstanceName(gitRemote),
        cloneUrl: session?.gitRemoteUrl,
      },
      {
        provider: option.provider,
        mode: "interactive",
        label: `${option.label} ${paneConfigs.length + 1}`,
        model: option.model,
        isolatedWorktree: false,
        managed: false,
        kind: option.kind,
        codexInstance,
      },
    );
    setActionError(result.success ? null : result.error || "The clone could not be requested.");
  };

  const confirmForget = () => {
    if (!forgetTarget || !sessionId) return;
    forgetMachinePanes(sessionId, forgetTarget.machineId);
    setForgetTarget(null);
  };

  // Sent once and never again by this screen: the request list shows what
  // became of it. A pause or stop carries the autopilot's id only as a hint;
  // while the tab's state is not reported there is none, and a stop needs
  // none.
  const sendAutopilot = (kind: Exclude<AutopilotRequestKind, "start">) => {
    if (!sessionId || !autopilotPane) return;
    const action = autopilotActionRequest(kind, autopilot?.autopilot?.autopilot_id);
    if (!action) return;
    const result = controlPaneAutopilot(sessionId, autopilotPane.pane_id, action);
    setActionError(result.success ? null : result.error ?? "The request could not be sent.");
  };

  const startAutopilot = (spec: AutopilotSpec) => {
    if (!sessionId || !autopilotPane) return { success: false };
    const result = controlPaneAutopilot(sessionId, autopilotPane.pane_id, { kind: "start", spec: { ...spec } });
    if (result.success) setAutopilotSheet(null);
    return result;
  };

  const dismissRename = () => {
    setRenameTarget(null);
    setRenameDraft("");
  };

  const saveRename = () => {
    const trimmed = renameDraft.trim();
    if (
      !renameTarget
      || !renameTargetExists
      || !connected
      || !sessionIsRunning
      || !trimmed
    ) {
      if (!renameTargetExists) dismissRename();
      return;
    }
    updatePaneLabel(renameTarget.pane_id, trimmed);
    dismissRename();
  };


  if (!sessionId || !session) {
    return (
      <section className="flex h-full flex-col items-center justify-center bg-[#f7f7fa] p-6 text-center dark:bg-[#111115]">
        <h1 className="text-xl font-extrabold">Session unavailable</h1>
        <p className="mt-2 text-sm text-[#686873] dark:text-[#aaaab6]">It may have been deleted or your project access may have changed.</p>
        <button type="button" onClick={onBack} className="mt-4 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white">Back to sessions</button>
      </section>
    );
  }

  const projectName = displayProjectName(session.workingDir, session.gitRemote);
  const selectedIsTerminal = selectedPane?.kind === "terminal";
  const selectedIsAntigravity = selectedIsTerminal && selectedPane?.provider === "antigravity";
  const selectedIsBot = selectedPane?.mode === "deadloop";
  // A saved Pi tab, or any other retired provider's: listed, never running.
  const selectedIsRetired = isRetiredProviderModel(selectedPane?.provider, selectedPane?.model);
  // Open is offered by the project's state, not by whether one machine runs
  // it: for a closed project, and again while a connected machine that owns
  // tabs is not running an open one. Never for a
  // machine that is offline, which nothing here can start.
  const openAction = projectOpenModel.openAction;
  const openRequest = projectOpenModel.request;
  const canOpenProject = connected && openAction !== undefined && openRequest !== null;
  const openProjectLabel = openProjectActionLabel(openAction);
  const canCompose = selectedPaneId !== null && !selectedIsBot && !selectedIsRetired && !selectedIsAntigravity;
  const canSend = canCompose && connected && sessionIsRunning && !selectedRefusal;
  const hostLabel = projectHostLabel(instances, session.hostname);
  const stoppedActions = selectedHost?.stopped;
  const projectId = (session.projectId !== session.id ? session.projectId : undefined)
    ?? machineProjectTarget?.projectId ?? session.projectId;
  const projectContext = projectId ? {
    id: projectId,
    name: projectName,
    machineId: machineProjectTarget?.projectId === projectId ? machineProjectTarget?.machineId : undefined,
  } : undefined;
  const retainedTerminal = mountedTerminal?.sessionId === sessionId
    && paneConfigs.some((pane) => pane.pane_id === mountedTerminal.paneId && pane.kind === "terminal")
    ? mountedTerminal : null;
  const terminalIsOpen = terminalPaneId !== null
    && selectedPaneId === terminalPaneId
    && retainedTerminal?.paneId === terminalPaneId;
  // The retained terminal's own pane, which need not be the selected one.
  // Its screen still reads, but keys and sizes would only be refused.
  const retainedRefusal = retainedTerminal
    ? readOnlyTabReason(paneConfigs.find((pane) => pane.pane_id === retainedTerminal.paneId))
      ?? tabHosts.tabs.get(retainedTerminal.paneId)?.refusal
    : undefined;
  // Closing a tab ends its agent, and its autopilot with it; rebooting the
  // agent brings the autopilot back paused. Each confirmation says so.
  const closeAutopilotNote = closeTarget
    ? closeTabAutopilotNote(autopilotStatuses.get(closeTarget.pane_id) ?? null)
    : undefined;
  const rebootAutopilotNote = rebootTarget
    ? rebootAgentAutopilotNote(autopilotStatuses.get(rebootTarget.pane_id) ?? null)
    : undefined;

  return (
    <ProjectWorkersWorkspace key={`${accountId}:${projectId ?? sessionId}`} project={projectContext} paneSelectionRequested={false}
      overviewSummary="This project's tabs and its autonomous workers."
      renderOverviewPanels={(selectInteractive) => (
        // The phone's part of the Overview: the project's tabs, each a row
        // that opens it. Built from the Overview's own parts, like the
        // desktop panels, so the page reads as one thing.
        <section aria-label="Interactive project" className="flex min-w-0 flex-col gap-8">
          <h2 className="sr-only">Interactive project</h2>
          <OverviewSection title="Tabs" level={3}>
            {paneConfigs.length ? (
              <ul className={`${overviewCard} divide-y divide-gray-100 overflow-hidden dark:divide-gray-700/60`}>
                {paneConfigs.map((pane) => {
                  const row = overviewTabRow(pane, paneStatuses[paneKey(pane.pane_id)], tabHosts.tabs.get(pane.pane_id), autopilotStatuses.get(pane.pane_id)?.kind, sessionIsRunning);
                  return (
                    <li key={pane.pane_id}>
                      <button
                        type="button"
                        title={tabHosts.tabs.get(pane.pane_id)?.refusal}
                        onClick={() => { selectInteractive(); selectPane(pane.pane_id); }}
                        className="flex min-h-11 w-full items-center gap-2.5 px-3 py-2 text-left hover:bg-gray-50 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-blue-500 dark:hover:bg-gray-700/40"
                      >
                        <span aria-hidden="true" className={`h-2 w-2 shrink-0 rounded-full ${row.dot}`} />
                        <span className="min-w-0 flex-1">
                          <span className="block truncate text-sm font-medium text-gray-900 dark:text-gray-100">{paneLabel(pane)}</span>
                          <span className={`block truncate ${overviewMuted}`}>{row.detail}</span>
                        </span>
                        <ChevronRight aria-hidden="true" className="h-4 w-4 shrink-0 text-gray-400" />
                      </button>
                    </li>
                  );
                })}
              </ul>
            ) : (
              <OverviewEmpty>No tabs yet. Use + to add an interactive agent. Workers do not create tabs.</OverviewEmpty>
            )}
          </OverviewSection>
        </section>
      )}
    >
    {(workspace) => (
    <section aria-label="Mobile session activity" className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-[#f7f7fa] text-[#18181b] dark:bg-[#111115] dark:text-[#f7f7fa]">
      {!connected && (
        <button type="button" onClick={onReconnect} className="flex shrink-0 items-center justify-center gap-2 border-b border-amber-200 bg-amber-50 px-4 py-2 text-xs font-bold text-amber-800 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
          <WifiOff className="h-4 w-4" /> Offline · tap to reconnect
        </button>
      )}

      {/* Switching panes is the thing done constantly here, so it sits in the
          top row; the project's identity is read once and takes the small line
          beneath. Account left entirely — it navigates away from the session,
          and the home screen has it. */}
      <div className="shrink-0 border-b border-[#dedee7] px-4 pt-3 pb-2.5 dark:border-[#383842]">
        <div className="flex items-center gap-2">
          <button type="button" aria-label="Back to coding sessions" onClick={onBack} className="-ml-2 flex h-11 w-11 shrink-0 items-center justify-center rounded-lg text-[#686873] hover:bg-[#efeff5] dark:text-[#aaaab6] dark:hover:bg-[#25252d]"><ArrowLeft className="h-5 w-5" /></button>
          <div className="no-scrollbar flex min-w-0 flex-1 items-center gap-2 overflow-x-auto">
            {workspace.overviewTab}
            {paneConfigs.length > 0 ? paneConfigs.map((pane) => {
              const selected = pane.pane_id === selectedPaneId && !workspace.active;
              const paneStatus = paneStatuses[paneKey(pane.pane_id)];
              const statusSuffix = paneIsAwaitingAnswerStatus(paneStatus)
                ? " · pending answer"
                : paneStatus
                  ? " · working"
                  : "";
              // The pane's machine, once the project spans machines or the
              // pane cannot be used there.
              const host = tabHosts.tabs.get(pane.pane_id);
              const hostname = host?.badge ? host.hostname : undefined;
              const hostState = host && host.state !== "running" ? tabHostStateLabel(host.state) : undefined;
              // On autopilot, or with a paused one: a glyph, because the chip
              // has no room for another word, and the name read out says it.
              // An ended autopilot is not marked. The glyph stands inside the
              // chip, so the row is no wider, and a chip naming a machine
              // still gives way within the row. A tab with no autopilot keeps
              // exactly the chip and the name it had.
              const autopilotStatus = autopilotStatuses.get(pane.pane_id);
              const autopilotMark = autopilotStatus ? autopilotMarkerLabel(autopilotStatus.kind) : null;
              const autopilotGlyph = (layout: string) => autopilotStatus && autopilotMark ? (
                <Repeat
                  aria-hidden="true"
                  data-testid="chip-autopilot-glyph"
                  data-autopilot={autopilotStatus.kind}
                  className={`h-3 w-3 shrink-0 ${layout} ${autopilotStatus.kind === "on" ? "text-[#6d5efc]" : "text-amber-500 opacity-60"}`}
                />
              ) : null;
              // A chip naming a machine puts it on a second line, and is never
              // wider than the row: on one line a phone's row (about 200px)
              // could not hold even "Claude 2 · zoo-006 (stopped)", and a long
              // name pushed the machine's state out of view. Each line gives
              // way on its own; the state and the pane's status stay whole.
              // Flex items drop edge spaces, hence whitespace-pre; the name
              // read out is the whole text, which a truncated chip no longer
              // shows.
              const chipName = hostname
                ? `${paneLabel(pane)} · ${hostname}${hostState ? ` (${hostState})` : ""}${statusSuffix}${autopilotMark ? `, ${autopilotMark}` : ""}`
                : autopilotMark
                  ? `${paneLabel(pane)}${statusSuffix}, ${autopilotMark}`
                  : undefined;
              return (
                <button key={pane.pane_id} type="button" aria-pressed={selected} aria-label={chipName} title={host?.refusal} onClick={() => { workspace.selectInteractive(); selectPane(pane.pane_id); }} className={`min-h-11 shrink-0 rounded-full border px-3 py-1.5 text-xs font-bold ${hostname ? "flex max-w-full flex-col items-center justify-center leading-tight" : ""} ${selected ? "border-[#6d5efc] text-[#6d5efc]" : "border-[#dedee7] text-[#686873] dark:border-[#383842] dark:text-[#aaaab6]"} ${host?.refusal && !selected ? "opacity-60" : ""}`}>
                  {hostname ? (
                    <>
                      {autopilotMark ? (
                        <span className="flex max-w-full items-center gap-1">
                          {autopilotGlyph("")}
                          <span className="min-w-0 truncate">{paneLabel(pane)}</span>
                        </span>
                      ) : (
                        <span className="max-w-full truncate">{paneLabel(pane)}</span>
                      )}
                      <span className="flex max-w-full text-[11px] font-normal">
                        <span className="min-w-0 truncate">{hostname}</span>
                        {hostState && <span className="shrink-0 whitespace-pre">{` · ${hostState}`}</span>}
                        {statusSuffix && <span className="shrink-0 whitespace-pre">{statusSuffix}</span>}
                      </span>
                    </>
                  ) : (
                    <>
                      {autopilotGlyph("mr-1 inline-block align-[-0.125em]")}
                      {paneLabel(pane)}
                      {statusSuffix}
                    </>
                  )}
                </button>
              );
            }) : (
              <span className="shrink-0 text-xs text-[#686873] dark:text-[#aaaab6]">Waiting for panes…</span>
            )}
            {workspace.tabs}
          </div>
          <button type="button" aria-label="Add agent" onClick={openNewPane} className="inline-flex h-11 w-11 shrink-0 items-center justify-center rounded-full bg-[#6d5efc] text-white"><Plus className="h-4 w-4" /></button>
          {/* Hidden on the Overview, whose actions are its own, while a tab
              chip leads back. A project with no tabs has no chip, and the
              Overview is remembered per project, so there this is the only
              way to Open project or Manage project. Its pane items are
              disabled without a selected pane. */}
          {(!workspace.active || paneConfigs.length === 0) && <button type="button" aria-label="More actions" onClick={() => setMoreOpen(true)} className="-mr-2 flex h-11 w-11 shrink-0 items-center justify-center rounded-lg text-[#686873] hover:bg-[#efeff5] dark:text-[#aaaab6] dark:hover:bg-[#25252d]"><MoreVertical className="h-5 w-5" /></button>}
        </div>

        <div className="mt-1.5 flex items-center gap-2">
          {/* Still the screen's heading, just no longer the largest thing on
              it — losing the h1 would leave the screen without one. */}
          {/* The heading is the project alone; the target rides beside it, so
              the screen keeps a heading that names one thing. */}
          <div className="flex min-w-0 flex-1 items-baseline gap-1.5">
            <h1 className="shrink-0 max-w-[55%] truncate text-sm font-bold">{projectName}</h1>
            <span className="min-w-0 flex-1 truncate text-xs text-[#686873] dark:text-[#aaaab6]" title={hostLabel.title}>
              {hostLabel.text || session.workingDir || "Unknown target"}
            </span>
          </div>
          {/* The project's state: what the server recorded, or, while nobody
              has recorded one, open while something runs it. */}
          <span data-testid="project-open-state" className={`shrink-0 rounded-full px-2.5 py-1 text-[0.68rem] font-extrabold ${projectOpenModel.state === "open" ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300" : "bg-[#efeff5] text-[#686873] dark:bg-[#25252d] dark:text-[#aaaab6]"}`}>
            {projectOpenModel.stateLabel}
          </span>
        </div>
        {/* Which login the selected tab spends. Only for a tab on a named
            one, and only for people who may see its name. */}
        {selectedLoginName && !workspace.active && (
          <p className="mt-1 truncate text-xs text-[#686873] dark:text-[#aaaab6]">Codex login: <span className="font-bold">{selectedLoginName}</span></p>
        )}
      </div>

      {actionError && <div className="mx-4 mt-3 flex shrink-0 items-center gap-2 rounded-xl border border-red-300 bg-red-50 px-3 py-2 text-xs text-red-700 dark:border-red-900 dark:bg-red-950/40 dark:text-red-300"><AlertTriangle className="h-4 w-4 shrink-0" /> {actionError}</div>}

      {/* The selected tab's provider is retired (a saved Pi tab). Its history
          still reads; say why nothing else can be done with it. */}
      {selectedIsRetired && !workspace.active && !terminalIsOpen && (
        <p role="status" className="mx-4 mt-3 flex shrink-0 items-start gap-2 rounded-xl border border-red-200 bg-red-50 px-3 py-2 text-xs text-red-700 dark:border-red-900 dark:bg-red-950/30 dark:text-red-300">
          <AlertTriangle aria-hidden="true" className="mt-px h-4 w-4 shrink-0" />
          <span>
            {isRetiredPiProvider(selectedPane?.provider)
              ? `${PI_RETIRED_MESSAGE} This tab's history is available, but it cannot receive input or be restarted.`
              : "This historical pane uses a retired provider. Its history is available, but it cannot receive input or be restarted."}
          </span>
        </p>
      )}

      {/* The selected pane belongs to a machine that is not running the
          project, or that this viewer may not use. Its history still reads;
          say which machine it needs and offer it. */}
      {selectedRefusal && !workspace.active && !terminalIsOpen && (
        <div role="status" className="mx-4 mt-3 shrink-0 rounded-xl border border-amber-300 bg-amber-50 px-3 py-2 text-xs text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
          <p className="flex items-start gap-2"><AlertTriangle aria-hidden="true" className="mt-px h-4 w-4 shrink-0" /> {selectedRefusal}</p>
          {stoppedActions?.canForget && (
            <div className="mt-2 flex flex-wrap gap-2">
              {stoppedActions.canForget && (
                <button
                  type="button"
                  disabled={!connected}
                  onClick={() => setForgetTarget({
                    machineId: stoppedActions.machineId,
                    hostname: stoppedActions.hostname,
                    copy: forgetMachineTabsCopy(stoppedActions.hostname),
                  })}
                  className="min-h-11 rounded-xl border border-amber-300 px-3 py-2 text-xs font-bold disabled:opacity-40 dark:border-amber-800"
                >
                  Forget {stoppedActions.hostname}&apos;s tabs
                </button>
              )}
            </div>
          )}
        </div>
      )}

      {/* The tab's Codex login is signed out or gone. Shown over the raw
          terminal too, whose own line cannot offer Sign in. */}
      {selectedPane?.provider === "codex" && selectedPane.codex_instance && (
        <CodexTabLoginNotice
          key={`${sessionId}:${selectedPane.pane_id}`}
          variant="mobile"
          pane={selectedPane}
          sessionId={sessionId}
          hostname={selectedHost?.hostname ?? selectedPane.hostname ?? "its machine"}
          exitStatus={codexTabExits[selectedPane.pane_id]}
          // The machine must run the project before the login matters.
          hidden={Boolean(selectedRefusal) || workspace.active}
          onReboot={() => setRebootTarget(selectedPane)}
        />
      )}

      <AddPaneLaunches launches={launches} onDismiss={dismissAddPaneRequest} variant="mobile" />
      {/* What became of each autopilot request. One that was not confirmed
          stays here until it is dismissed; nothing sends it again. */}
      <AutopilotRequestNotices
        requests={autopilotRequestList}
        tabLabel={(paneId) => {
          const pane = paneConfigs.find((candidate) => candidate.pane_id === paneId);
          return pane ? paneLabel(pane) : undefined;
        }}
        onDismiss={dismissAutopilotRequest}
        variant="mobile"
      />

      {workspace.content}
      {retainedTerminal && (
        <section hidden={!terminalIsOpen || workspace.active} aria-label="Mobile terminal" className={terminalIsOpen && !workspace.active ? "flex flex-1 min-h-0 flex-col bg-[#0a0a0a] text-white" : "hidden"}>
          <div className="flex shrink-0 items-center justify-between border-b border-neutral-800 px-2 py-1.5">
            <button type="button" onClick={() => setTerminalPaneId(null)} className="flex min-h-11 items-center gap-2 rounded-lg px-2 py-2 text-sm font-bold hover:bg-neutral-800"><ArrowLeft className="h-5 w-5" /> Conversation</button>
            <span className="truncate px-2 text-xs text-neutral-400">{selectedPane ? paneLabel(selectedPane) : `Pane ${retainedTerminal.paneId}`}</span>
          </div>
          {/* The session's refusal banner is hidden while the terminal is
              open, so the terminal says why it takes no input. */}
          {retainedRefusal && (
            <p role="status" className="flex shrink-0 items-start gap-2 border-b border-neutral-800 px-3 py-2 text-xs text-amber-300">
              <AlertTriangle aria-hidden="true" className="mt-px h-4 w-4 shrink-0" /> {retainedRefusal}
            </p>
          )}
          {/* The composer and its autopilot notice are hidden while the
              terminal is open, so the terminal carries the notice: an open
              terminal shows the selected tab. */}
          {terminalIsOpen && !workspace.active && autopilot && autopilotPane && (
            <MobileAutopilotTerminalNotice
              model={autopilot}
              shownReason={retainedRefusal}
              onAction={sendAutopilot}
              onStop={() => setAutopilotSheet({ kind: "stop", paneId: autopilotPane.pane_id })}
              onDetails={() => setAutopilotSheet({ kind: "details", paneId: autopilotPane.pane_id })}
            />
          )}
          <div className="flex min-h-0 flex-1 flex-col"><TerminalPane key={`${sessionId}:${retainedTerminal.paneId}`} paneId={retainedTerminal.paneId} visible={terminalIsOpen && !workspace.active} inputDisabledReason={retainedRefusal} /></div>
          <MobileTerminalKeyBar paneId={retainedTerminal.paneId} connected={connected} disabledReason={retainedRefusal} />
        </section>
      )}
      <div hidden={workspace.active || terminalIsOpen} className={workspace.active || terminalIsOpen ? "hidden" : "flex min-h-0 flex-1 flex-col"}>

      <MobileActivityLog
        conversationKey={conversationKey}
        visible={!workspace.active && !terminalIsOpen}
        firstMessage={visibleActivity[0]?.key}
        lastMessage={visibleActivity.at(-1)?.key}
        count={visibleActivity.length}
        onFollowChange={followActivity}
      >
        {selectedPlanReviews.length > 0 && (
          <div className="mb-3 space-y-2">
            {selectedPlanReviews.map((plan) => {
              // Answering optimistically drops the review, while the server
              // refuses it for a machine that is not running the project.
              const planRefusal = readOnlyTabReason(selectedPane) ?? tabHosts.tabs.get(plan.paneId)?.refusal;
              return (
                <div key={plan.toolUseId} className="rounded-2xl border border-amber-400 bg-white p-3.5 dark:border-amber-700 dark:bg-[#1b1b21]">
                  <span className="rounded-full bg-amber-100 px-2.5 py-1 text-[0.68rem] font-extrabold uppercase text-amber-800 dark:bg-amber-950/60 dark:text-amber-200">plan review</span>
                  <p className="mt-2 text-sm font-semibold">Pane {plan.paneId} wants to use {plan.toolName}.</p>
                  {planRefusal && <p role="status" className="mt-2 text-sm text-amber-800 dark:text-amber-200">{planRefusal}</p>}
                  <div className="mt-3 flex gap-2"><button type="button" disabled={Boolean(planRefusal)} title={planRefusal} onClick={() => answerPlanReview(plan.toolUseId, false)} className="flex-1 rounded-xl border border-red-300 py-2 text-sm font-bold text-red-600 disabled:opacity-40 dark:border-red-900 dark:text-red-300">Deny</button><button type="button" disabled={Boolean(planRefusal)} title={planRefusal} onClick={() => answerPlanReview(plan.toolUseId, true)} className="flex-1 rounded-xl bg-emerald-600 py-2 text-sm font-bold text-white disabled:opacity-40">Approve</button></div>
                </div>
              );
            })}
          </div>
        )}

        {selectedActivity.length > visibleActivity.length && (
          <button type="button" onClick={showEarlier} className="mb-3 w-full rounded-xl border border-[#dedee7] bg-white px-3 py-2 text-xs font-bold dark:border-[#383842] dark:bg-[#1b1b21]">
            Show earlier loaded activity
          </button>
        )}
        {selectedPaneId !== null && paneHasMore[paneKey(selectedPaneId)] && (
          <button type="button" onClick={() => loadMoreMessages(selectedPaneId)} className="mb-3 w-full rounded-xl border border-[#dedee7] bg-white px-3 py-2 text-xs font-bold dark:border-[#383842] dark:bg-[#1b1b21]">
            Load older activity for {selectedPane ? paneLabel(selectedPane) : `pane ${selectedPaneId}`}
          </button>
        )}

        {visibleActivity.length > 0 ? (
          <div className="space-y-2.5">
            {visibleActivity.map((item) => {
              const key = `${sessionId}:${item.key}`;
              return (
                <MobileEventCard
                  key={item.key}
                  item={item}
                  expanded={expandedMessages.has(key)}
                  onToggle={() => toggleMessage(key)}
                  answeredQuestions={answeredQuestions}
                  onApprove={approve}
                  onReject={reject}
                  disabledReason={readOnlyTabReason(paneConfigs.find((pane) => pane.pane_id === item.paneId)) ?? tabHosts.tabs.get(item.paneId)?.refusal}
                />
              );
            })}
          </div>
        ) : (
          <div className="flex min-h-60 flex-col items-center justify-center px-5 text-center">
            <div className="rounded-2xl bg-[#efeff5] p-3 dark:bg-[#25252d]">{connected ? <Wifi className="h-6 w-6 text-[#686873]" /> : <WifiOff className="h-6 w-6 text-[#686873]" />}</div>
            {connected && selectedIsAntigravity ? (
              <h2 className="mt-3 text-lg font-extrabold">Sign in and follow the conversation in Antigravity’s terminal.</h2>
            ) : connected && selectedIsTerminal && !selectedIsRetired ? (
              <>
                {/* A terminal pane records every turn, so none at all means no
                    conversation has started — it is very likely still at a
                    startup prompt, where typed prose does something else
                    entirely. Saying "No activity yet" made that look like a
                    healthy, quiet agent. */}
                <h2 className="mt-3 text-lg font-extrabold">This agent hasn&apos;t started a conversation yet</h2>
                <p className="mt-1 max-w-sm text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
                  It may still be starting up, or waiting at a prompt of its own — asking whether to
                  resume a previous session, for example. Messages typed here go to it as
                  keystrokes, so they will not do what you mean until it is ready.
                </p>
                <button
                  type="button"
                  aria-label="Open raw terminal to finish setting up this agent"
                  onClick={openRawTerminal}
                  className="mt-4 inline-flex items-center gap-2 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white"
                >
                  <SquareTerminal className="h-4 w-4" /> Open raw terminal
                </button>
              </>
            ) : (
              <>
                <h2 className="mt-3 text-lg font-extrabold">{connected ? "No activity yet" : "No cached activity"}</h2>
                <p className="mt-1 text-sm text-[#686873] dark:text-[#aaaab6]">{connected ? "Instructions and agent activity for this pane will appear here." : "Reconnect to retrieve this pane's activity."}</p>
              </>
            )}
          </div>
        )}
      </MobileActivityLog>

      <div className="shrink-0 border-t border-[#dedee7] bg-[#f7f7fa] p-3 pb-[max(0.75rem,env(safe-area-inset-bottom))] dark:border-[#383842] dark:bg-[#111115]">
        {refused.map((entry) => (
          // The server refused it, so it is neither unconfirmed nor waiting:
          // show why, and keep its text to restore. It is never resent.
          <div key={entry.id} role="status" aria-live="polite" className="mb-1.5 flex items-start gap-2 rounded-xl border border-red-300 bg-red-50 px-3 py-2 text-xs text-red-800 dark:border-red-900 dark:bg-red-950/40 dark:text-red-200">
            <AlertTriangle aria-hidden="true" className="mt-0.5 h-4 w-4 shrink-0" />
            <span className="min-w-0 flex-1">
              Your message was not delivered: {entry.error}
              {!followUp && <button type="button" onClick={() => {
                setFollowUp(entry.text);
                dismissTerminalDelivery(entry.id);
              }} className="ml-2 underline font-bold">Restore draft</button>}
              <button type="button" onClick={() => dismissTerminalDelivery(entry.id)} className="ml-2 underline font-bold">Dismiss</button>
            </span>
          </div>
        ))}
        {selectedDeliveries.length > refused.length && unconfirmed.length === 0 && (
          <p role="status" className="mb-1.5 text-xs text-[#686873] dark:text-[#aaaab6]">Sent to terminal. Waiting for the agent to record it.</p>
        )}
        {unconfirmed.length > 0 && (
          <div role="status" aria-live="polite" className="mb-1.5 flex items-start gap-2 rounded-xl border border-amber-300 bg-amber-50 px-3 py-2 text-xs text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
            <AlertTriangle aria-hidden="true" className="mt-0.5 h-4 w-4 shrink-0" />
            <span className="min-w-0 flex-1">
              {unconfirmed.length === 1
                ? "No confirmation that the agent recorded your last message."
                : `No confirmation that the agent recorded ${unconfirmed.length} of your messages.`}
              {" "}
              A terminal dialog may have consumed it, or recording may be delayed. Check the terminal before sending again.
              <button type="button" aria-label="Open raw terminal to check this message" onClick={openRawTerminal} className="ml-1 underline font-bold">
                Open raw terminal
              </button>
              {!followUp && <button type="button" onClick={() => {
                const entry = unconfirmed[0];
                setFollowUp(entry.text);
                dismissTerminalDelivery(entry.id);
              }} className="ml-2 underline font-bold">Restore draft</button>}
              <button type="button" onClick={() => unconfirmed.forEach((entry) => dismissTerminalDelivery(entry.id))} className="ml-2 underline font-bold">Dismiss</button>
            </span>
          </div>
        )}
        {/* Autopilot is a second attribute: its notice stands beside the
            status below, never in its place, and leaves the composer usable.
            A state notice, like the one for an unconfirmed send; starting is
            among the tab's occasional actions. Nothing is shown while the
            tab's state is not reported. */}
        {autopilot && autopilotPane && (
          <MobileAutopilotNotice
            model={autopilot}
            modes={autopilotEntry?.state?.omp_modes}
            startInFlight={autopilotStartPending}
            onAction={sendAutopilot}
            onStop={() => setAutopilotSheet({ kind: "stop", paneId: autopilotPane.pane_id })}
            onDetails={() => setAutopilotSheet({ kind: "details", paneId: autopilotPane.pane_id })}
            onStartAgain={() => setAutopilotSheet({ kind: "start", paneId: autopilotPane.pane_id })}
          />
        )}
        {connected && selectedStatus && <div role="status" aria-live="polite" className={`mb-1.5 flex w-fit max-w-full items-center gap-1.5 rounded-full px-2.5 py-1 text-xs font-bold ${selectedIsAwaitingAnswer ? "bg-amber-100 text-amber-800 dark:bg-amber-950/60 dark:text-amber-200" : "bg-[#eeecff] text-[#5b4de0] dark:bg-[#292452] dark:text-[#c8c1ff]"}`}>{selectedIsAwaitingAnswer ? <AlertTriangle aria-hidden="true" className="h-3.5 w-3.5 shrink-0" /> : <LoaderCircle aria-hidden="true" className="h-3.5 w-3.5 shrink-0 animate-spin" />}<span className="truncate">{selectedStatus}</span></div>}
        {!connected && canCompose && <p className="mb-1.5 text-[11px] text-amber-700 dark:text-amber-300">You can keep drafting while offline. Reconnect to send.</p>}
        {connected && !sessionIsRunning && canCompose && <p className="mb-1.5 text-[11px] text-amber-700 dark:text-amber-300">You can draft a message, but this project must be running before it can be sent.</p>}
        {connected && sessionIsRunning && canCompose && selectedRefusal && <p className="mb-1.5 text-[11px] text-amber-700 dark:text-amber-300">You can draft a message, but it cannot be sent: {selectedRefusal}</p>}
        {selectedIsBot && selectedPaneId !== null && <details className="mb-2 text-sm">
          <summary className="min-h-11 cursor-pointer">Earlier bot instructions</summary>
          <p>Original provider: {selectedPane?.provider}. This retained history is read-only. New autonomous workers are created and approved independently.</p>
          <p className="whitespace-pre-wrap break-words">{selectedPane?.prompt || "No saved bot prompt is available."}</p>
        </details>}
        {selectedIsAntigravity ? (
          <button type="button" disabled={!connected} onClick={openRawTerminal} className="min-h-11 w-full rounded-xl bg-[#6d5efc] px-4 text-sm font-bold text-white disabled:opacity-40">
            Open Antigravity terminal
          </button>
        ) : <div className="flex items-end gap-2">
          <textarea value={followUp} onChange={(event) => setFollowUp(event.target.value)}
            enterKeyHint="send"
            onKeyDown={(event) => {
              if (event.key !== "Enter" || event.shiftKey || event.nativeEvent.isComposing || event.nativeEvent.keyCode === 229) return;
              event.preventDefault();
              if (canSend && !event.repeat) sendFollowUp();
            }} rows={2} placeholder={selectedIsBot ? "Legacy bot history is read-only" : selectedIsRetired ? "This tab is read-only" : selectedIsTerminal ? "Message this terminal conversation" : "Steer this session and pane"} disabled={!canCompose} className="min-h-[2.75rem] flex-1 resize-none rounded-xl border border-[#dedee7] bg-white px-3 py-2 text-sm outline-none focus:border-[#6d5efc] disabled:opacity-50 dark:border-[#383842] dark:bg-[#1b1b21]" />
          <button type="button" aria-label={selectedIsTerminal ? "Send conversation message" : "Send follow-up"} disabled={!canSend || !followUp.trim()} onClick={sendFollowUp} className="flex h-11 w-11 shrink-0 items-center justify-center rounded-xl bg-[#6d5efc] text-white disabled:opacity-40"><Send className="h-5 w-5" /></button>
        </div>}
      </div>
      </div>

      {newPaneOpen && loginStep && (
        <div className="fixed inset-0 z-[95] flex items-end bg-black/45" onClick={() => setNewPaneOpen(false)}>
          <div ref={loginStepRef} tabIndex={-1} role="dialog" aria-modal="true" aria-label="Add agent" onClick={(event) => event.stopPropagation()} className="max-h-[82dvh] w-full overflow-y-auto rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl outline-none dark:border-[#383842] dark:bg-[#111115]">
            <div className="flex items-center justify-between"><div className="min-w-0"><h2 className="text-xl font-extrabold">Add agent</h2><p className="mt-1 break-words text-sm text-[#686873] dark:text-[#aaaab6]">{loginStep.option.label} on {loginStep.hostname}</p></div><button type="button" aria-label="Close add agent" onClick={() => setNewPaneOpen(false)} className="flex h-11 w-11 shrink-0 items-center justify-center rounded-lg hover:bg-[#efeff5] dark:hover:bg-[#25252d]"><X className="h-5 w-5" /></button></div>
            {/* Shown until the person leaves it, also while the machine's
                list is gone for a moment after a lost connection. */}
            <div className="mt-3 rounded-2xl border border-[#dedee7] bg-white py-1 dark:border-[#383842] dark:bg-[#1b1b21]">
              <CodexInstancePicker
                key={loginStep.machineId}
                machineId={loginStep.machineId}
                sessionId={sessionId}
                hostname={loginStep.hostname}
                onCreate={(codexInstance) => {
                  workspace.selectInteractive();
                  createPane(loginStep.option, { machineId: loginStep.machineId, codexInstance });
                }}
                onBack={() => setLoginStep(null)}
              />
            </div>
          </div>
        </div>
      )}

      {newPaneOpen && !loginStep && (
        <div className="fixed inset-0 z-[95] flex items-end bg-black/45" onClick={() => setNewPaneOpen(false)}>
          <div role="dialog" aria-modal="true" aria-label="Add agent" onClick={(event) => event.stopPropagation()} className="max-h-[82dvh] w-full overflow-y-auto rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <div className="flex items-center justify-between"><div><h2 className="text-xl font-extrabold">Add agent</h2><p className="mt-1 text-sm text-[#686873] dark:text-[#aaaab6]">Choose a profile allowed by this project's cluster policy.</p></div><button type="button" aria-label="Close add agent" onClick={() => setNewPaneOpen(false)} className="flex h-11 w-11 shrink-0 items-center justify-center rounded-lg hover:bg-[#efeff5] dark:hover:bg-[#25252d]"><X className="h-5 w-5" /></button></div>
            {/* "+" creates an interactive agent and nothing else. An
                autonomous worker is created from Overview. */}
            {/* Where the agent runs, when there is a real choice: the same
                choices, groups and reasons as the desktop new-tab menu. */}
            {machineChoices.showChoice && (
              <fieldset className="mt-3">
                <legend className="text-sm font-bold">Run on</legend>
                {groupMachineChoices(machineChoices.choices).map((group) => (
                  <div key={group.key} role="group" aria-label={group.label} className="mt-2 space-y-2">
                    <p aria-hidden="true" className="text-[0.68rem] font-extrabold uppercase tracking-wide text-[#686873] dark:text-[#aaaab6]">{group.label}</p>
                    {group.choices.map((choice) => (
                      <label key={choice.key} title={choice.disabledReason} className={`flex min-h-11 items-start gap-3 rounded-2xl border p-3 ${selectedMachineKey === choice.key && !choice.disabledReason ? "border-[#6d5efc]" : "border-[#dedee7] dark:border-[#383842]"} bg-white dark:bg-[#1b1b21] ${choice.disabledReason ? "opacity-50" : ""}`}>
                        <input
                          type="radio"
                          name="mobile-new-agent-machine"
                          value={choice.key}
                          checked={selectedMachineKey === choice.key}
                          disabled={Boolean(choice.disabledReason)}
                          onChange={() => setMachineKey(choice.key)}
                          className="mt-1 h-4 w-4 shrink-0 accent-[#6d5efc]"
                        />
                        <span className="min-w-0">
                          <span className="block truncate font-bold">{choice.hostname}</span>
                          <span className="mt-0.5 block text-xs text-[#686873] dark:text-[#aaaab6]">{machineChoiceDetail(choice)}</span>
                        </span>
                      </label>
                    ))}
                  </div>
                ))}
              </fieldset>
            )}
            {needsMachine && <p className="mt-3 text-xs text-[#686873] dark:text-[#aaaab6]">Choose where the agent runs first.</p>}
            <div className="mt-4 space-y-2">
              {launchOptions.map((option) => {
                const offer: ProviderOffer = needsMachine ? {} : providerOfferOn(targetMachine, option.provider);
                const button = (
                  <button
                    key={option.key}
                    type="button"
                    disabled={needsMachine || Boolean(offer.disabledReason)}
                    title={offer.disabledReason ?? offer.noteTitle}
                    onClick={() => {
                      if (option.provider === "codex" && targetMachine?.machineId && codexLoginStepNeeded(targetLogins)) {
                        setLoginStep({ machineId: targetMachine.machineId, hostname: targetMachine.hostname, option });
                        return;
                      }
                      workspace.selectInteractive();
                      createPane(option);
                    }}
                    className="flex w-full items-center justify-between rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left disabled:opacity-40 dark:border-[#383842] dark:bg-[#1b1b21]"
                  >
                    <span>
                      <span className="block font-bold">{option.label}</span>
                      <span className="mt-0.5 block text-xs text-[#686873] dark:text-[#aaaab6]">{offer.disabledReason ?? offer.note ?? (option.kind === "terminal" ? "Interactive TUI" : "Coding activity pane")}</span>
                    </span>
                    <Plus className="h-5 w-5 text-[#6d5efc]" />
                  </button>
                );
                // The first named login is added from here; afterwards the
                // login step offers it. The entry itself still creates the
                // agent at once.
                if (option.provider !== "codex" || needsMachine || offer.disabledReason
                  || !targetMachine?.machineId || !codexFirstLoginOffered(targetLogins)) return button;
                const { machineId, hostname } = targetMachine;
                return (
                  <div key={option.key}>
                    {button}
                    <button
                      type="button"
                      aria-label={`Add a Codex login on ${hostname}`}
                      onClick={() => setAddingLogin({ machineId, hostname })}
                      className="min-h-11 px-3.5 text-sm font-bold text-[#6d5efc] dark:text-[#a79dff]"
                    >
                      Add a login
                    </button>
                  </div>
                );
              })}
              {launchOptions.length === 0 && <div className="rounded-2xl border border-[#dedee7] bg-white p-4 text-sm text-[#686873] dark:border-[#383842] dark:bg-[#1b1b21] dark:text-[#aaaab6]">Waiting for the project's launch policy, or no profiles are currently allowed.</div>}
            </div>
            {/* Inside the sheet, whose backdrop would close it on a tap in
                the dialog. */}
            {addingLogin && (
              <CodexInstancesDialog
                machineId={addingLogin.machineId}
                sessionId={sessionId}
                hostname={addingLogin.hostname}
                startAdding
                onClose={() => setAddingLogin(null)}
              />
            )}
          </div>
        </div>
      )}

      {moreOpen && (
        <div className="fixed inset-0 z-[95] flex items-end bg-black/45" onClick={() => setMoreOpen(false)}>
          <div role="dialog" aria-modal="true" aria-label="Pane actions" onClick={(event) => event.stopPropagation()} className="max-h-[82dvh] w-full overflow-y-auto rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <div className="flex items-center justify-between">
              <h2 className="text-lg font-extrabold">{selectedPane ? paneLabel(selectedPane) : "No pane selected"}</h2>
              <button type="button" aria-label="Close actions" onClick={() => setMoreOpen(false)} className="rounded-lg p-2 hover:bg-[#efeff5] dark:hover:bg-[#25252d]"><X className="h-5 w-5" /></button>
            </div>
            <div className="mt-3 space-y-2">
              {/* One Open for the whole project. It is shown while there is
                  something to open, and, disabled with the reason, while
                  nothing runs the project and it cannot be opened from here. */}
              {(openAction !== undefined || !sessionIsRunning) && (
                <button
                  type="button"
                  aria-label={openProjectLabel}
                  disabled={!canOpenProject}
                  title={!connected
                    ? "Reconnect before opening this project"
                    : !openRequest
                      ? "No unambiguous machine was found for this project"
                      : !openAction
                        // A machine runs it or was asked to, and this
                        // screen has not heard from its instance yet.
                        ? projectOpenModel.machines.some((machine) => machine.part === "starting" || machine.part === "running")
                          ? "This project is already starting"
                          : "No connected machine of this project can be started now"
                        : openAction.kind === "open_again" ? "Open this project again" : "Open this project"}
                  onClick={() => {
                    if (!canOpenProject || !openAction || !openRequest) return;
                    setMoreOpen(false);
                    setOpenProjectConfirm({ action: openAction, request: openRequest });
                  }}
                  className="flex w-full items-center gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left font-bold disabled:opacity-40 dark:border-[#383842] dark:bg-[#1b1b21]"
                >
                  <FolderOpen className="h-5 w-5 shrink-0 text-[#6d5efc]" /> {openProjectLabel}
                </button>
              )}
              {/* Which machines are not in line with the project's state,
                  each with the server's reason. No machine is started or
                  stopped alone from here. */}
              {projectOpenModel.notice.length > 0 && (
                <ul role="status" aria-label="Machines not following this project" className="space-y-1 rounded-2xl border border-amber-300 bg-amber-50 px-3.5 py-2.5 text-xs leading-5 text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
                  {projectOpenModel.notice.map((line) => (
                    <li key={line.key} data-notice-kind={line.kind} className="break-words">
                      {line.text}{line.reason ? ` ${line.reason}` : ""}
                    </li>
                  ))}
                </ul>
              )}
              <button type="button" aria-label="Open raw terminal" disabled={!selectedIsTerminal || selectedIsRetired} onClick={() => {
                if (selectedPaneId === null) return;
                setMoreOpen(false);
                openRawTerminal();
              }} className="flex w-full items-center gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left font-bold disabled:opacity-40 dark:border-[#383842] dark:bg-[#1b1b21]"><SquareTerminal className="h-5 w-5 shrink-0 text-[#686873] dark:text-[#aaaab6]" /> Raw terminal</button>
              {summarySupported && (
                <button type="button" aria-label="Open work summary" disabled={selectedPaneId === null} onClick={() => { setMoreOpen(false); setSummaryOpen(true); }} className="flex w-full items-center gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left font-bold disabled:opacity-40 dark:border-[#383842] dark:bg-[#1b1b21]"><History className="h-5 w-5 shrink-0 text-[#686873] dark:text-[#aaaab6]" /> Work summary</button>
              )}
              {/* Starting autopilot is an occasional action; so are Stop and
                  Stop now while the tab's state is not reported. A tab with a
                  current autopilot has its actions in the state notice. */}
              {loopPromptPane && (
                <button
                  type="button"
                  disabled={Boolean(loopPromptDisabledReason)}
                  title={loopPromptDisabledReason}
                  onClick={() => {
                    setMoreOpen(false);
                    setLoopPromptSheetPaneId(loopPromptPane.pane_id);
                  }}
                  className="flex w-full items-start gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left dark:border-[#383842] dark:bg-[#1b1b21]"
                >
                  <RotateCw aria-hidden="true" className={`mt-0.5 h-5 w-5 shrink-0 text-[#686873] dark:text-[#aaaab6] ${loopPromptDisabledReason ? "opacity-40" : ""}`} />
                  <span className="min-w-0">
                    <span className={`block font-bold ${loopPromptDisabledReason ? "opacity-40" : ""}`}>{LOOP_PROMPT_ACTION_LABEL}</span>
                    {/* A phone has this line in place of a tooltip. */}
                    <span className="mt-0.5 block text-xs font-normal text-[#686873] dark:text-[#aaaab6]">
                      {loopPromptDisabledReason ?? "APAS sends the prompt once and does not watch the loop."}
                    </span>
                  </span>
                </button>
              )}
              {autopilot && autopilotPane && (
                <MobileAutopilotActions
                  model={autopilot}
                  startInFlight={autopilotStartPending}
                  onStart={() => {
                    setMoreOpen(false);
                    setAutopilotSheet({ kind: "start", paneId: autopilotPane.pane_id });
                  }}
                  onAction={(kind) => {
                    setMoreOpen(false);
                    sendAutopilot(kind);
                  }}
                />
              )}
              <button
                type="button"
                aria-label="Rename conversation"
                disabled={!selectedPane || !connected || !sessionIsRunning || Boolean(selectedRefusal)}
                title={!selectedPane
                  ? "Select a pane to rename its conversation"
                  : !connected
                    ? "Reconnect before renaming this conversation"
                    : !sessionIsRunning
                      ? "Open this project before renaming its conversation"
                      : selectedRefusal ?? "Rename this conversation"}
                onClick={() => {
                  if (!selectedPane || !connected || !sessionIsRunning || selectedRefusal) return;
                  setMoreOpen(false);
                  setRenameTarget(selectedPane);
                  setRenameDraft(paneLabel(selectedPane));
                }}
                className="flex w-full items-center gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left font-bold disabled:opacity-40 dark:border-[#383842] dark:bg-[#1b1b21]"
              >
                <Pencil className="h-5 w-5 shrink-0 text-[#686873] dark:text-[#aaaab6]" /> Rename conversation
              </button>
              {!selectedIsBot && !selectedIsRetired && <button type="button" aria-label="Reboot this pane" disabled={!selectedPane || Boolean(selectedRefusal)} title={selectedRefusal} onClick={() => { setMoreOpen(false); setRebootTarget(selectedPane ?? null); }} className="flex w-full items-center gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left font-bold disabled:opacity-40 dark:border-[#383842] dark:bg-[#1b1b21]"><RotateCcw className="h-5 w-5 shrink-0 text-[#686873] dark:text-[#aaaab6]" /> Reboot this pane</button>}
              <button type="button" aria-label="Close this pane" disabled={!selectedPane || Boolean(selectedRefusal)} title={selectedRefusal} onClick={() => { setMoreOpen(false); setCloseTarget(selectedPane ?? null); }} className="flex w-full items-center gap-3 rounded-2xl border border-red-200 bg-white p-3.5 text-left font-bold text-red-700 disabled:opacity-40 dark:border-red-900 dark:bg-[#1b1b21] dark:text-red-300"><Trash2 className="h-5 w-5 shrink-0" /> Close this pane</button>
              {/* Different scope from the four above, and the only place it can
                  live: project management is per-project, so there is no
                  session-independent screen to move it to. */}
              <button type="button" aria-label="Manage project" onClick={() => { setMoreOpen(false); setManageOpen(true); }} className="mt-1 flex w-full items-center gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left font-bold dark:border-[#383842] dark:bg-[#1b1b21]"><Settings2 className="h-5 w-5 shrink-0 text-[#686873] dark:text-[#aaaab6]" /> Manage project</button>
            </div>
          </div>
        </div>
      )}

      {renameTarget && (
        <div className="fixed inset-0 z-[96] flex items-end bg-black/45" onClick={dismissRename}>
          <form
            role="dialog"
            aria-modal="true"
            aria-label={`Rename ${paneLabel(renameTarget)}`}
            onClick={(event) => event.stopPropagation()}
            onSubmit={(event) => {
              event.preventDefault();
              saveRename();
            }}
            className="w-full rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]"
          >
            <div className="flex items-center justify-between">
              <div>
                <h2 className="text-lg font-extrabold">Rename conversation</h2>
                <p className="mt-1 text-sm text-[#686873] dark:text-[#aaaab6]">This changes the selected pane&apos;s name everywhere.</p>
              </div>
              <button type="button" aria-label="Close rename conversation" onClick={dismissRename} className="rounded-lg p-2 hover:bg-[#efeff5] dark:hover:bg-[#25252d]"><X className="h-5 w-5" /></button>
            </div>
            <label htmlFor="mobile-conversation-name" className="mt-4 block text-sm font-bold">Conversation name</label>
            <input
              id="mobile-conversation-name"
              value={renameDraft}
              onChange={(event) => setRenameDraft(event.target.value)}
              autoFocus
              onFocus={(event) => event.currentTarget.select()}
              className="mt-2 w-full rounded-xl border border-[#dedee7] bg-white px-3 py-2.5 text-base outline-none focus:border-[#6d5efc] dark:border-[#383842] dark:bg-[#1b1b21]"
            />
            <div className="mt-4 flex gap-2.5">
              <button type="button" onClick={dismissRename} className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
              <button
                type="submit"
                aria-label="Save conversation name"
                disabled={!renameDraft.trim() || !connected || !sessionIsRunning || !renameTargetExists}
                className="flex-1 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white disabled:opacity-40"
              >
                Save
              </button>
            </div>
          </form>
        </div>
      )}

      {openProjectConfirm && (
        <div className="fixed inset-0 z-[96] flex items-end bg-black/45" onClick={() => setOpenProjectConfirm(null)}>
          <div role="dialog" aria-modal="true" aria-label={openProjectConfirm.action.confirmation.title} onClick={(event) => event.stopPropagation()} className="max-h-[82dvh] w-full overflow-y-auto rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <h2 className="break-words text-lg font-extrabold">{openProjectConfirm.action.confirmation.title}</h2>
            {/* The model's own lines: the machines whose tabs start, the
                ones that already run it, and, of an offline tab owner, that
                its tabs start when it reconnects. */}
            {openProjectConfirm.action.confirmation.body.map((paragraph) => (
              <p key={paragraph} className="mt-1.5 break-words text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">{paragraph}</p>
            ))}
            <div className="mt-4 flex gap-2.5">
              <button type="button" onClick={() => setOpenProjectConfirm(null)} className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
              <button type="button" onClick={() => {
                // Sent once. What became of it is the state the server
                // reports afterwards; a request that did not leave this
                // browser says so and is not kept for later.
                const sent = openProject(openProjectConfirm.request.machineId, openProjectConfirm.request.projectId);
                setOpenProjectConfirm(null);
                setActionError(sent ? null : NOTHING_SENT_TEXT);
              }} className="flex-1 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white">{openProjectActionLabel(openProjectConfirm.action)}</button>
            </div>
          </div>
        </div>
      )}

      {cloneTarget && (
        <div className="fixed inset-0 z-[96] flex items-end bg-black/45" onClick={() => setCloneTarget(null)}>
          <div role="dialog" aria-modal="true" aria-label={cloneTarget.copy.title} onClick={(event) => event.stopPropagation()} className="w-full rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <h2 className="text-lg font-extrabold">{cloneTarget.copy.title}</h2>
            {cloneTarget.copy.body.map((paragraph) => (
              <p key={paragraph} className="mt-1.5 break-words text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">{paragraph}</p>
            ))}
            <div className="mt-4 flex gap-2.5">
              <button type="button" onClick={() => setCloneTarget(null)} className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
              <button type="button" disabled={!connected} onClick={confirmClone} className="flex-1 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white disabled:opacity-40">Clone and start</button>
            </div>
          </div>
        </div>
      )}

      {forgetTarget && (
        <div className="fixed inset-0 z-[96] flex items-end bg-black/45" onClick={() => setForgetTarget(null)}>
          <div role="dialog" aria-modal="true" aria-label={forgetTarget.copy.title} onClick={(event) => event.stopPropagation()} className="w-full rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <h2 className="text-lg font-extrabold">{forgetTarget.copy.title}</h2>
            {forgetTarget.copy.body.map((paragraph) => (
              <p key={paragraph} className="mt-1.5 text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">{paragraph}</p>
            ))}
            <div className="mt-4 flex gap-2.5">
              <button type="button" onClick={() => setForgetTarget(null)} className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
              <button type="button" disabled={!connected} onClick={confirmForget} className="flex-1 rounded-xl bg-red-600 px-4 py-2.5 text-sm font-bold text-white disabled:opacity-40">Forget tabs</button>
            </div>
          </div>
        </div>
      )}

      {/* The same prompt, timing and limit choices and the same statement as
          the desktop dialog. Nothing is sent until Start autopilot is
          pressed, and only once. */}
      {/* One message, sent once; the sheet says first that APAS does not
          watch the loop it asks for. */}
      {loopPromptSheetOpen && loopPromptPane && (
        <LoopPromptDialog
          variant="sheet"
          sessionId={sessionId ?? undefined}
          paneId={loopPromptPane.pane_id}
          tabLabel={paneLabel(loopPromptPane)}
          hostname={loopPromptHost}
          disabledReason={loopPromptDisabledReason}
          onClose={() => setLoopPromptSheetPaneId(null)}
        />
      )}
      {autopilot && autopilotPane && autopilotSheetKind === "start" && (
        <AutopilotStartDialog
          variant="sheet"
          sessionId={sessionId ?? undefined}
          tabLabel={paneLabel(autopilotPane)}
          hostname={autopilotHost}
          sharedCheckout={!autopilotPane.worktree_path}
          last={autopilot.lastEnded?.spec}
          onCancel={() => setAutopilotSheet(null)}
          onStart={startAutopilot}
        />
      )}
      {autopilot && autopilotPane && autopilotSheetKind === "stop" && (
        <MobileAutopilotStopSheet
          tabLabel={paneLabel(autopilotPane)}
          model={autopilot}
          onChoose={(kind) => {
            setAutopilotSheet(null);
            sendAutopilot(kind);
          }}
          onClose={() => setAutopilotSheet(null)}
        />
      )}
      {autopilot && autopilotPane && autopilotSheetKind === "details" && (
        <MobileAutopilotDetailsSheet
          tabLabel={paneLabel(autopilotPane)}
          model={autopilot}
          onClose={() => setAutopilotSheet(null)}
        />
      )}

      {rebootTarget && (
        <div className="fixed inset-0 z-[96] flex items-end bg-black/45" onClick={() => setRebootTarget(null)}>
          <div role="dialog" aria-modal="true" aria-label={`Reboot ${paneLabel(rebootTarget)}`} onClick={(event) => event.stopPropagation()} className="w-full rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <h2 className="text-lg font-extrabold">Reboot {paneLabel(rebootTarget)}?</h2>
            {/* The reassurance is the point, and it is what the desktop
                promises too: the respawn is on the same session, so the agent
                comes back with its conversation rather than a blank one. */}
            <p className="mt-1.5 text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
              The running process is killed and respawned on the same session, so the agent resumes
              with its prior conversation.
            </p>
            {rebootAutopilotNote && (
              <p role="note" className="mt-2 rounded-xl border border-amber-300 bg-amber-50 px-3 py-2 text-sm leading-5 text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
                {rebootAutopilotNote}
              </p>
            )}
            <div className="mt-4 flex gap-2.5">
              <button type="button" onClick={() => setRebootTarget(null)} className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
              <button type="button" onClick={() => { rebootPane(rebootTarget.pane_id); setRebootTarget(null); }} className="flex-1 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white">Reboot pane</button>
            </div>
          </div>
        </div>
      )}

      {closeTarget && (
        <div className="fixed inset-0 z-[96] flex items-end bg-black/45" onClick={() => setCloseTarget(null)}>
          <div role="dialog" aria-modal="true" aria-label={`Close ${paneLabel(closeTarget)}`} onClick={(event) => event.stopPropagation()} className="w-full rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]">
            <h2 className="text-lg font-extrabold">Close {paneLabel(closeTarget)}?</h2>
            <p className="mt-1.5 text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
              {closeTarget.worktree_path
                ? "This pane has its own worktree. Choose what happens to that work."
                : "The agent in this pane is stopped and the pane is removed."}
            </p>
            {closeAutopilotNote && (
              <p role="note" className="mt-2 rounded-xl border border-amber-300 bg-amber-50 px-3 py-2 text-sm leading-5 text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
                {closeAutopilotNote}
              </p>
            )}
            {closeTarget.worktree_path ? (
              <div className="mt-4 space-y-2">
                {([
                  ["merge_and_remove", "Merge into the branch, then remove"],
                  ["leave_as_branch", "Keep the branch, remove the pane"],
                  ["discard", "Discard the work"],
                ] as const).map(([action, label]) => (
                  <button key={action} type="button" onClick={() => closePane(closeTarget, action)} className={`w-full rounded-2xl border p-3.5 text-left font-bold ${action === "discard" ? "border-red-200 text-red-700 dark:border-red-900 dark:text-red-300" : "border-[#dedee7] dark:border-[#383842]"} bg-white dark:bg-[#1b1b21]`}>{label}</button>
                ))}
                <button type="button" onClick={() => setCloseTarget(null)} className="w-full rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
              </div>
            ) : (
              <div className="mt-4 flex gap-2.5">
                <button type="button" onClick={() => setCloseTarget(null)} className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]">Cancel</button>
                <button type="button" onClick={() => closePane(closeTarget)} className="flex-1 rounded-xl bg-red-600 px-4 py-2.5 text-sm font-bold text-white">Close pane</button>
              </div>
            )}
          </div>
        </div>
      )}

      {manageOpen && <MobileProjectManageSheet onClose={() => setManageOpen(false)} />}

      {summaryOpen && selectedPaneId !== null && (
        <MobilePaneWorkSummarySheet
          connected={connected}
          sessionId={sessionId}
          paneId={selectedPaneId}
          panes={paneConfigs}
          onSelectPane={selectPane}
          onClose={() => setSummaryOpen(false)}
        />
      )}
    </section>
    )}
    </ProjectWorkersWorkspace>
  );
}
