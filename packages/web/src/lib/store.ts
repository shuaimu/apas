import { create } from "zustand";
import {
  isOmpQuestionInput, loadOmpQuestionStates, mergeOmpQuestionMessages,
  ompQuestionKey, parseOmpQuestionResult, saveOmpQuestionStates,
  type AnswerOmpQuestionMessage, type AnswerOmpQuestionRequest, type OmpQuestionState,
} from "./ompQuestions";
import { loadTerminalDeliveries, saveTerminalDeliveries, type PendingDelivery } from "./terminalDelivery";
import {
  decodeBase64,
  emitTerminal,
  encodeBase64,
  type TerminalLifecycle,
} from "./terminalBus";
import {
  deleteSnapshot as deleteSnapshotIdb,
  loadAllSnapshots as loadAllSnapshotsIdb,
  saveSnapshot as saveSnapshotIdb,
} from "./sessionCacheDb";
import {
  canonicalDeepseekModel,
  DEEPSEEK_DEFAULT_MODEL,
  isRetiredPiProvider,
  isRetiredProviderModel,
  PI_RETIRED_MESSAGE,
} from "./providerOptions";
import {
  PANE_STATUS_PENDING_ANSWER,
  paneIsAwaitingAnswerStatus,
  paneIsWorkingStatus,
} from "./paneStatus";
import {
  LEGACY_MACHINE_KEY,
  liveSessionCliClientId,
  PROJECT_INSTANCES_CAPABILITY,
  parseSessionInstances,
  primaryInstance,
  resolvePaneInstance,
  selectSessionInstances,
  type SessionInstance,
} from "./projectInstances";
import { noRuntimeAccessReason } from "./tabHosts";
import {
  parseMachinePart,
  parseOpenState,
  parseProjectHosts,
  parseProjectOpenStateFrame,
  NOTHING_SENT_TEXT,
  PROJECT_OPEN_STATE_CAPABILITY,
  type MachinePart,
  type OpenState,
  type ProjectHostInfo,
  type ProjectOpenReport,
} from "./projectOpenState";
import { parseMachineProviders } from "./machineChoice";
import { receiveWorkerMessage } from "./workers";
import type { AutopilotAction, AutopilotPromptChange, CodexInstanceAction, PaneAutopilotSummary } from "@apas/protocol";
import {
  AUTOPILOT_OFFLINE_TEXT,
  autopilotRequestKind,
  autopilotSummaryFromState,
  paneAutopilotKey,
  parsePaneAutopilotFrame,
  TAB_AUTOPILOT_CAPABILITY,
  type AutopilotRequest,
  type PaneAutopilotEntry,
} from "./autopilot";
import {
  parseProjectAutopilotPromptsFrame,
  PROJECT_AUTOPILOT_PROMPTS_CAPABILITY,
  type AutopilotPromptsRequest,
  type ProjectAutopilotPrompts,
} from "./autopilotPrompts";
import {
  CODEX_INSTANCES_CAPABILITY,
  codexMachineView,
  normalizeCodexInstanceName,
  parseCodexInstancesFrame,
  type CodexInstanceRequest,
  type CodexInstancesByMachine,
} from "./codexInstances";
import { parseUsageLimits } from "./usageLimitStatus";

// UUID generator with fallback for environments without crypto.randomUUID
function generateId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  // Fallback UUID v4 generator
  return 'xxxxxxxx-xxxx-4xxx-yxxx-xxxxxxxxxxxx'.replace(/[xy]/g, (c) => {
    const r = Math.random() * 16 | 0;
    const v = c === 'x' ? r : (r & 0x3 | 0x8);
    return v.toString(16);
  });
}

export interface Message {
  id: string;
  role: "user" | "assistant" | "system";
  content: string;
  timestamp: Date;
  /** Exact UTC storage timestamp. Distinct rows can share a JS millisecond. */
  serverCreatedAt?: string;
  outputType?: OutputType;
  sessionId?: string;
  paneId?: number;
  /** On this page's own unconfirmed send: the server refused it, and why
   *  (`mutation_ack` for `input`). The text stays here to recover. Cleared
   *  if an echo later shows it was delivered after all. */
  deliveryError?: string;
}

export interface CliClient {
  id: string;
  name?: string;
  status: "online" | "offline" | "busy";
  version?: string;
  lastSeen?: string;
  activeSession?: string;
}

export type CliLifecycleOperation = "reboot_cli";
export type CliLifecyclePhase =
  | "accepted"
  | "preparing"
  | "reconnecting"
  | "handoff"
  | "reconciling"
  | "succeeded"
  | "failed"
  | "timed_out";
export type PanePreservationMode =
  | "live_adoptable"
  | "restart_required_on_cli_reboot"
  | "structured_pane_may_resume";

export interface PanePreservationInfo {
  pane_id: number;
  mode: PanePreservationMode;
  runtime_id?: string | null;
}

export interface CliLifecycleInventory {
  persistent_terminal_hosting: boolean;
  panes: PanePreservationInfo[];
}

export interface CliLifecycleStatus {
  sessionId: string;
  requestId: string;
  /** The instance the operation is for. Absent for the primary of an older
   *  server, which names no machine. */
  machineId?: string;
  operation: CliLifecycleOperation;
  phase: CliLifecyclePhase;
  message?: string;
  inventory?: CliLifecycleInventory;
  startedAt: number;
  updatedAt: number;
}

export interface SessionInfo {
  id: string;
  /** Stable project identity from `.apas`. Sidebar groups by this so moving
   * the project directory doesn't create a duplicate entry. Falls back to `id`
   * for legacy rows that pre-date the column. */
  projectId?: string;
  cliClientId?: string;
  workingDir?: string;
  hostname?: string;
  /** Canonical `host/owner/repo` of the project's git `origin` remote. The
   * sidebar groups projects that share this value under one repo header.
   * Undefined means "no remote" (its own sidebar group). */
  gitRemote?: string;
  /** Raw cloneable `origin` URL, used to prefill the clone URL when creating
   * a new instance under this repo. */
  gitRemoteUrl?: string;
  status: string;
  createdAt?: string;
  isShared?: boolean;
  ownerEmail?: string;
  shareRole?: "owner" | "user";
  isActive?: boolean;
  isWorking?: boolean;
  /** The session's panes and whether each is working. `isWorking` above only
   *  says whether *anything* is, which cannot answer which agent is idle. */
  panes?: SessionPaneSummary[];
  /** The project's attached instances, one per machine. Absent from older
   *  servers and when nothing is attached; `hostname` then describes the
   *  session. Pushed `session_instances` frames update it in place, so read
   *  it through `selectSessionInstances`. */
  instances?: SessionInstance[];
  /** The project's recorded open state (`SessionInfo.open_state`). Absent
   *  while nobody has recorded it and from older servers: the project is
   *  then shown from what runs. A pushed `project_open_state` frame updates
   *  it in place between two list polls. */
  openState?: OpenState;
}

export interface SessionPaneSummary {
  pane_id: number;
  label?: string | null;
  kind: string;
  provider: string;
  model?: string | null;
  /** See `PaneConfig.machine_id`. */
  machine_id?: string | null;
  /** See `PaneConfig.hostname`. */
  hostname?: string | null;
  /** See `PaneConfig.codex_instance`. The server's session list does not say
   *  it; it is filled in here for a session whose roster this page holds. */
  codex_instance?: string | null;
  is_working?: boolean;
  awaiting_answer?: boolean;
  idle_since?: string | null;
  usage_limited?: UsageLimitedStatus & { resets_at?: string };
  /** Autopilot availability and condition of an OMP terminal tab, without
   *  its prompt. Absent for other panes and from older servers. A pushed
   *  `pane_autopilot_state` updates it in place between two list polls. */
  autopilot?: PaneAutopilotSummary | null;
}

/** Request-keyed creation feedback. Local terminal results survive until dismissed. */
export type CreationOperation = {
  requestId: string;
  machineId: string;
  startedAt: number;
} & ({
  source: "clone";
  status: "pending";
  instanceName: string;
  gitRemote: string;
} | {
  source: "local";
  status: "pending" | "registered" | "failed" | "unconfirmed";
  path: string;
  clusterOwnerUserId?: string;
  project?: MachineProject;
  error?: string;
});

export interface UsageLimitWindow {
  utilization: number; // 0.0 to 1.0+
  resetsAt?: string; // ISO 8601 timestamp
}

export interface UsageLimits {
  fiveHour?: UsageLimitWindow;
  sevenDay?: UsageLimitWindow;
  fetchedAt?: string;
  usageLimited?: UsageLimitedStatus;
}

export interface UsageLimitedStatus {
  window: string;
  resetsAt?: string;
  /** Provider model family this block applies to; absent means account-wide. */
  model?: string;
  /**
   * Account-wide utilization for the same window. This is enriched from a
   * live usage payload for display; privacy-preserving pane snapshots omit it.
   */
  allModelsUtilization?: number;
}

export type Provider = "claude" | "codex" | "minimax" | "glm" | "deepseek" | "opencode" | "antigravity" | "pi" | "omp" | "cursor-agent";

/** Providers that can run a tab. The retired ones stay in `Provider` so a
 *  saved tab and an older frame still parse. */
export type SupportedProvider = Exclude<Provider, "minimax" | "glm" | "pi">;

export type UsageLimitsByProvider = Partial<Record<SupportedProvider, UsageLimits>>;

export interface CliUsageLimits {
  cliClientId: string;
  limits: UsageLimits;
}

export interface MachineInfo {
  machineId: string;
  hostname: string;
  os: string;
  arch: string;
  daemonVersion?: string;
  /** Whether the machine has a DeepSeek key, never the key: the page that
   *  sets one only needs to say whether it is there. */
  deepseekBackend?: {
    apiBaseUrl?: string;
    apiKeyConfigured: boolean;
  };
  lastSeen?: string;
  /** Which terminal providers the machine's daemon can launch. Absent means
   *  unknown: an older daemon reports nothing, and that must not read as
   *  "not installed". A list is the daemon's whole answer. */
  providers?: MachineProviderStatus[];
}

/** One provider's availability on a machine, as its daemon found it. */
export interface MachineProviderStatus {
  /** The wire's provider value. A provider this build does not know is kept
   *  and simply never matches a tab it offers. */
  provider: string;
  /** The daemon found an executable it would launch. */
  installed: boolean;
  version?: string;
  /** The daemon can install it by itself (today only OMP). */
  canInstall: boolean;
}

export interface MachineProject {
  projectId: string;
  name?: string;
  path: string;
  isRunning: boolean;
  preferredMachineId?: string;
  pid?: number;
  /** Resident-set size in KiB, reported by daemon in heartbeat. */
  memoryKb?: number;
  lastError?: string;
  /** Canonical `host/owner/repo` of the checkout's origin, so a project that
   *  has never started still groups under its repository. Absent without an
   *  origin and from older daemons. */
  gitRemote?: string;
  /** The project's recorded open state, filled in by the server. Absent
   *  while it is not recorded, for a viewer that may not read the project,
   *  and from older servers. */
  openState?: OpenState;
  /** This machine's part in the project, filled in by the server. Absent
   *  when it has none (it owns no tabs of the project and does not run it),
   *  and from older servers. */
  part?: MachinePart;
  /** The server's sentence for why `part` is not started or still runs. */
  partReason?: string;
  /** The other machines that own tabs of the project or run it, never this
   *  one. Absent when there is none and from older servers. */
  otherHosts?: ProjectHostInfo[];
}

export interface MachineWithProjects {
  machine: MachineInfo;
  projects: MachineProject[];
  clusterOwnerUserId?: string;
  clusterAccess?: "owner" | "member";
  sharedProvisioningAvailable?: boolean;
  localProjectRegistrationAvailable?: boolean;
  /** The machine's daemon is connected to the server now. A machine's
   *  `lastSeen` cannot say this: disconnects stamp it too. */
  daemonConnected?: boolean;
  /** Connected and able to run a project's instance beside instances on
   *  other machines. Connected without it means an older daemon that needs a
   *  reboot to update. */
  projectInstancesAvailable?: boolean;
}

// Map tool_use_id (e.g. "toolu_01Xwe...") to human-readable tool name (e.g. "Read", "Bash")
const toolNameMap = new Map<string, string>();

export type OutputType =
  | { type: "text" }
  | { type: "code"; language?: string }
  | { type: "tool_use"; tool: string; input: unknown; toolUseId?: string }
  | { type: "tool_result"; tool: string; success: boolean; toolUseId?: string }
  | { type: "approval_request"; toolCallId: string; tool: string; description: string }
  | { type: "system" }
  | { type: "error" };

export type ToastKind = "success" | "info" | "error";

export interface Toast {
  id: string;
  kind: ToastKind;
  message: string;
}

/// Snapshot of the message-related state for a single session. Stored
/// in-memory keyed by session_id so tab switches restore last-seen
/// messages instantly while the fresh server fetch is still in flight.
export interface SessionCacheEntry {
  messages: Message[];
  paneMessages: Record<string, Message[]>;
  paneHasMore: Record<string, boolean>;
  paneConfigs: PaneConfig[];
  /** Absent in snapshots written before this existed; read as "not received". */
  paneListReceived?: boolean;
  paneModes: Record<string, PaneType>;
  hasMoreMessages: boolean;
  isDualPane: boolean;
  answeredQuestions: Map<string, Record<string, string>>;
  cachedAt: number;
  /// Server's `created_at` for the most recent message represented in this
  /// snapshot. Persisted to IDB so that a tab restored from a previous
  /// browser session can fire a catchup with the right watermark instead
  /// of silently showing stale content forever (the in-memory
  /// `sessionLastCreatedAt` is fresh on every page load and cannot recover
  /// this on its own).
  lastCreatedAt?: string;
  /// Per-pane catchup watermarks (`String(paneId)` → server `created_at`)
  /// captured at snapshot time. Persisted so a page reload can fire the
  /// PRECISE per-pane catchup (`get_messages_per_pane_after`) instead of
  /// the session-level MIN cutoff. That MIN is dragged far into the past
  /// by any long-idle pane, and the server caps a single-cutoff catchup
  /// at 500 rows across ALL panes — so an actively-updating pane's newest
  /// messages can fall outside that window and never repaint after a
  /// reload (previously the user had to clear IndexedDB to see them).
  /// Per-pane watermarks fetch each pane's own tail, immune to both.
  paneLastCreatedAt?: Record<string, string>;
}

/// Wire shape of one entry in suggested-workers.md. Manager pane writes
/// these; Overview renders each as a card with Accept/Dismiss.
/// A user `input` we've sent but haven't yet seen the server echo back
/// as `user_input`. Persisted to localStorage so refresh / reconnect
/// can replay it. Removed once the matching echo arrives.
export interface PendingSend {
  /// Client-generated id. Matches the optimistic message's id (minus
  /// the `optimistic-` prefix) so ack handlers can link them.
  id: string;
  /// Target session — replay is only meaningful while the user is
  /// viewing this session.
  sessionId: string;
  /// Target pane within that session (null = no specific pane).
  paneId: number | null;
  paneType?: string;
  text: string;
  /// ms epoch when first enqueued.
  createdAt: number;
  /// How many times we've sent this. >1 means a reconnect retransmit.
  attempts: number;
}

export type PaneType = "deadloop" | "interactive";

/** Aggregated usage counters for one time window. snake_case to match the
 *  server's ServerToWeb::ProjectUsageStats payload verbatim. */
export interface UsageCounters {
  prompts: number;
  responses: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_creation_tokens: number;
  cost_usd: number;
}

export interface PaneUsageStats {
  pane_id: number;
  lifetime: UsageCounters;
  last_7d: UsageCounters;
  today: UsageCounters;
  last_active?: string;
}

export interface ProjectUsageStats {
  panes: PaneUsageStats[];
  lifetime: UsageCounters;
  last_7d: UsageCounters;
  today: UsageCounters;
  last_active?: string;
}

export interface EffectiveProjectPolicy {
  /** Retained from the wire for older servers and builds. Team mode is
   *  removed: nothing may read this to decide anything. */
  teamAvailable: boolean;
  allowedLaunchProfiles: string[];
  version: number;
  projectSuspended: boolean;
  noncompliantPaneIds: number[];
}

export function launchProfileKey(
  kind: PaneKind,
  provider: Provider,
  model?: string | null,
): string {
  let normalized = model?.trim().toLowerCase() || "default";
  if (isRetiredProviderModel(provider, model)) return "unsupported:retired";
  if (provider === "deepseek" && normalized === "default") {
    normalized = DEEPSEEK_DEFAULT_MODEL;
  } else {
    normalized = canonicalDeepseekModel(normalized) ?? normalized;
  }
  const frontend = provider === "deepseek"
    ? "claude"
    : provider;
  const backend = normalized.includes("deepseek") || provider === "deepseek"
      ? "deepseek"
      : "official";
  return `${kind}:${frontend}:${backend}:${normalized}`;
}

/**
 * Profile keys that named the same capability under an older model id.
 * Mirrors `shared::renamed_launch_profile_key`.
 *
 * The server rewrites stored policy on startup, so this only matters while a
 * policy written before that migration is still in hand — but without it the
 * capability silently vanishes from the menu, which is worse than the cost of
 * checking.
 */
export function launchProfileKeyAliases(key: string): string[] {
  const normalized = key.toLowerCase();
  if (normalized.endsWith(":deepseek:deepseek-flash")) {
    return [normalized, normalized.replace(/deepseek-flash$/, "deepseek-v4-flash")];
  }
  return [normalized];
}

function policyAllowsLaunch(
  policy: EffectiveProjectPolicy | undefined,
  kind: PaneKind,
  provider: Provider,
  model?: string | null,
): boolean {
  if (!policy || policy.projectSuspended) return false;
  const accepted = new Set(launchProfileKeyAliases(launchProfileKey(kind, provider, model)));
  return policy.allowedLaunchProfiles.some((key) => accepted.has(key.toLowerCase()));
}

/** How a pane hosts its agent. Mirrors `shared::PaneKind`.
 *  - "agent": headless stream-json worker (default, everything today).
 *  - "terminal": the provider's real TUI on a pty, rendered by xterm.js.
 *    Terminal panes publish no stream events, so they have no usage
 *    stats, status, diffs, or Tech Lead delegation. */
export type PaneKind = "agent" | "terminal";

export interface PaneConfig {
  pane_id: number;
  provider: Provider;
  mode: "deadloop" | "interactive";
  /** Absent on panes persisted before terminal panes existed → "agent". */
  kind?: PaneKind;
  session_id: string;
  is_paused: boolean;
  stop_requested?: boolean;
  prompt?: string;
  min_iteration_interval_minutes?: number;
  label?: string;
  model?: string;
  effort?: string;
  worktree_path?: string;
  role?: string;
  goal?: string;
  backstory?: string;
  plan_review_mode?: PlanReviewMode;
  /** v3.2 — worker mode. false (default) = autonomous, available for
   *  Tech-Lead delegation. true = manual, only the user chats with it. */
  manual_mode?: boolean;
  /** v3.5 — true = part of the team (Tech Lead can delegate, shows on
   *  Overview Pane Grid). false (default for legacy / TabBar + side
   *  chats) = not part of the team queue. */
  managed?: boolean;
  /** Machine whose project instance runs this pane, assigned by the server.
   *  Absent from older servers and for panes written before multi-machine
   *  instances; see `resolvePaneInstance` for where those are routed. */
  machine_id?: string | null;
  /** Display name of the pane's host. On an untagged pane it is the host the
   *  server last recorded the pane under, never proof of ownership. */
  hostname?: string | null;
  /** The named Codex instance the tab runs on: an opaque id that means
   *  something only on the tab's machine. Absent for that machine's Default
   *  login. Its name is in that machine's view (`codexInstances`), which only
   *  people with access to the machine receive. */
  codex_instance?: string | null;
}

/** A new tab, as `addPane` takes it. */
export interface AddPaneSpec {
  provider: string;
  mode: string;
  label?: string;
  prompt?: string;
  model?: string;
  isolatedWorktree?: boolean;
  initialRole?: {
    role?: string;
    goal?: string;
    backstory?: string;
    planReviewMode?: PlanReviewMode;
  };
  managed?: boolean;
  kind?: PaneKind;
  /** The named Codex instance a Codex terminal tab runs on, by id; absent for
   *  the machine's Default login. */
  codexInstance?: string;
}

/**
 * One correlated new-tab launch. `cloning` is the clone step of
 * `cloneAndAddPane`; `pending` waits for the server's first answer;
 * `starting` waits for the target machine's instance to start. `routed`,
 * `failed` and `unconfirmed` are final. `unconfirmed` means the answer was
 * lost (the connection dropped, or nothing came back in time) and the launch
 * may or may not have happened: it is reported, never resent.
 */
export type AddPaneRequestStatus =
  | "cloning"
  | "pending"
  | "starting"
  | "routed"
  | "failed"
  | "unconfirmed";

export interface AddPaneRequest {
  /** Key: the launch's first wire request id (the clone's, for a clone and
   *  add). */
  requestId: string;
  sessionId: string;
  /** The machine the tab was requested on; absent for the primary. Updated
   *  to the machine the server routed to. */
  machineId?: string;
  /** Host name to show for `machineId`, when known. */
  hostname?: string;
  status: AddPaneRequestStatus;
  /** The `add_pane` request id the server answers; unset until a clone and
   *  add has finished cloning. */
  addRequestId?: string;
  /** The clone step's request id, for a clone and add. */
  cloneRequestId?: string;
  provider: string;
  kind: PaneKind;
  label?: string;
  /** The pane id the server allocated, once there is one. */
  paneId?: number;
  error?: string;
  startedAt: number;
  updatedAt: number;
}

/** Where `cloneAndAddPane` clones the project. */
export interface CloneAndAddPaneTarget {
  machineId: string;
  /** Canonical `host/owner/repo`; the daemon also uses it to find a sibling
   *  checkout's URL when `cloneUrl` is absent. */
  gitRemote: string;
  instanceName: string;
  cloneUrl?: string;
  basePath?: string;
}

export type PaneWorkSummaryStatus =
  | "queued"
  | "generating"
  | "complete"
  | "partial"
  | "stale"
  | "failed"
  | "source_expired";

export type PaneWorkSummaryAvailability =
  | "available"
  | "cli_update_required"
  | "summarizer_disabled"
  | "summarizer_unavailable"
  | "unknown";

export interface PaneWorkSummary {
  protocolVersion: number;
  sessionId: string;
  paneId: number;
  windowStart: string;
  windowEnd: string;
  windowKind: "completed" | "current";
  status: PaneWorkSummaryStatus;
  summary?: string;
  sourceDigest: string;
  sourceMessageCount: number;
  sourceThrough?: string;
  generatedAt?: string;
  updatedAt?: string;
  provider?: string;
  model?: string;
  attempts: number;
  error?: string;
}

export interface PaneWorkSummaryCache {
  summaries: PaneWorkSummary[];
  availability: PaneWorkSummaryAvailability;
  loading: boolean;
  requestedAt?: number;
  error?: string;
}

export function paneWorkSummaryKey(sessionId: string, paneId: number): string {
  return `${sessionId}/${paneId}`;
}

export type PaneCleanupAction = "discard" | "merge_and_remove" | "leave_as_branch";

// Legacy pane_id constants (must match shared::PANE_ID_DEADLOOP / PANE_ID_INTERACTIVE)
export const PANE_ID_DEADLOOP = 1;
export const PANE_ID_INTERACTIVE = 2;
const usageProviderHints = new Map<string, Provider>();

export function storeDebugLog(...args: Parameters<typeof console.log>) {
  if (process.env.NODE_ENV !== "production") {
    console.log(...args);
  }
}

function normalizeProvider(raw: unknown): Provider | null {
  if (typeof raw === "string") {
    const normalized = raw.trim().toLowerCase();
    if (normalized === "minimax" || normalized === "mini_max") return "minimax";
    if (
      normalized === "claude" ||
      normalized === "anthropic" ||
      normalized === "claude-old" ||
      normalized === "claude_old"
    ) {
      // claude-old / claude_old are pre-streaming-switchover aliases — fold
      // them onto plain "claude" since the legacy --print interactive path
      // has been removed.
      return "claude";
    }
    if (normalized === "codex" || normalized === "openai" || normalized === "chatgpt") return "codex";
    if (normalized === "glm" || normalized === "zai" || normalized === "z.ai" || normalized === "zhipu") return "glm";
    if (normalized === "deepseek" || normalized === "deep_seek" || normalized === "deep-seek") return "deepseek";
    if (normalized === "antigravity") return "antigravity";
    if (normalized === "opencode") return "opencode";
    // Retired, and still parsed: an old roster or stored session names it.
    if (normalized === "pi") return "pi";
    if (normalized === "omp" || normalized === "oh-my-pi") return "omp";
    if (normalized === "cursor-agent" || normalized === "cursor_agent" || normalized === "cursor") return "cursor-agent";
  }
  return null;
}

// Map legacy pane_type string to numeric pane_id
function normalizePaneId(paneType: string | undefined, paneId: number | undefined): number | undefined {
  if (paneId != null) return paneId;
  if (!paneType) return undefined;
  const normalized = paneType.trim().toLowerCase();
  if (normalized === "deadloop" || normalized.includes("deadloop")) return PANE_ID_DEADLOOP;
  if (normalized === "interactive" || normalized.includes("interactive")) return PANE_ID_INTERACTIVE;
  // Try parsing as number (for stored messages with numeric string pane_type)
  const parsed = parseInt(normalized, 10);
  if (!isNaN(parsed)) return parsed;
  // Fallback: parse trailing numeric suffix from legacy composite formats.
  const suffixMatch = normalized.match(/(\d+)$/);
  if (suffixMatch) {
    const suffix = parseInt(suffixMatch[1], 10);
    if (!isNaN(suffix)) return suffix;
  }
  return undefined;
}

function normalizePaneModeHint(paneType: string | undefined): PaneType | undefined {
  if (!paneType) return undefined;
  const normalized = paneType.trim().toLowerCase();
  if (normalized === "deadloop" || normalized.includes("deadloop")) return "deadloop";
  if (normalized === "interactive" || normalized.includes("interactive")) return "interactive";
  return undefined;
}

function normalizeRawPaneId(rawPaneId: number | string | undefined): number | undefined {
  if (typeof rawPaneId === "number") {
    return isNaN(rawPaneId) ? undefined : rawPaneId;
  }
  if (typeof rawPaneId === "string") {
    const parsed = parseInt(rawPaneId, 10);
    return isNaN(parsed) ? undefined : parsed;
  }
  return undefined;
}

// Reverse map: numeric pane_id to legacy pane_type for wire compat
function legacyPaneType(paneId: number | undefined): string | undefined {
  if (paneId == null) return undefined;
  if (paneId === PANE_ID_DEADLOOP) return "deadloop";
  if (paneId === PANE_ID_INTERACTIVE) return "interactive";
  return undefined;
}

// Convert pane_id to string key for use in Record<string, ...>
export function paneKey(paneId: number): string {
  return String(paneId);
}

function collectPaneProviders(paneConfigs: PaneConfig[]): Set<Provider> {
  const seenProviders = new Set<Provider>();
  for (const pane of paneConfigs) {
    const normalized = normalizeProvider(pane.provider);
    if (normalized && normalized !== "minimax" && normalized !== "glm") {
      seenProviders.add(normalized);
    }
  }
  return seenProviders;
}

function inferUsageProvider(
  cliClientId: string,
  paneConfigs: PaneConfig[],
): Provider {
  const seenProviders = collectPaneProviders(paneConfigs);

  if (seenProviders.size === 1) {
    const provider = Array.from(seenProviders)[0];
    usageProviderHints.set(cliClientId, provider);
    return provider;
  }

  const hinted = usageProviderHints.get(cliClientId);
  if (hinted) return hinted;

  // Legacy servers may omit provider; in mixed-provider sessions those payloads
  // are typically Codex (last-write from periodic usage polling), so prefer Codex.
  if (seenProviders.size > 1) {
    if (seenProviders.has("codex")) {
      usageProviderHints.set(cliClientId, "codex");
      return "codex";
    }
    if (seenProviders.has("deepseek")) {
      usageProviderHints.set(cliClientId, "deepseek");
      return "deepseek";
    }
    usageProviderHints.set(cliClientId, "claude");
    return "claude";
  }

  return "claude";
}

interface AppState {
  // Auth state
  token: string | null;
  userId: string | null;
  userEmail: string | null;
  accountStatus: "active" | "suspended" | null;
  serverVersion: string | null;
  negotiatedCapabilities: Set<string>;
  isAuthenticated: boolean;

  // Connection state
  connected: boolean;
  sessionId: string | null;
  cliClientId: string | null; // Current CLI client ID for per-project settings
  ws: WebSocket | null;
  refreshInterval: NodeJS.Timeout | null;
  isAttached: boolean; // Whether we're attached to an active session
  reconnectAttempts: number;
  reconnectTimeout: NodeJS.Timeout | null;
  visibilityHandler: (() => void) | null;

  // CLI clients
  cliClients: CliClient[];

  // Capability and correlated progress for project CLI lifecycle controls.
  // Operations are keyed by request ID so they survive project navigation.
  // Inventories are per session, then per instance machine
  // (`LEGACY_MACHINE_KEY` for one that names no machine): each instance has
  // its own hosting capability and panes. Read through
  // `selectCliLifecycleInventory`.
  cliLifecycleInventories: Record<string, Record<string, CliLifecycleInventory>>;
  cliLifecycleOperations: Record<string, CliLifecycleStatus>;
  cliLifecycleLatestBySession: Record<string, string>;

  // Persisted sessions
  sessions: SessionInfo[];
  /** The latest pushed `session_instances` set per session. Also applied to
   *  the session's list entry; this record covers a session the list does
   *  not contain yet. Read through `selectSessionInstances`. */
  sessionInstances: Record<string, SessionInstance[]>;
  /** The latest `project_open_state` frame per project id: the recorded
   *  state, who set it, and each machine's part. Held only from a server
   *  that negotiated `project_open_state_v1`, and dropped with the socket
   *  and when this viewer attaches to another session; the next attach
   *  replays it. Read through `selectProjectOpenReport` and
   *  `buildProjectOpenModel` (`lib/projectOpenState.ts`). */
  projectOpenStates: Record<string, ProjectOpenReport>;
  /** Correlated new-tab launches by `AddPaneRequest.requestId`, for every
   *  session. Never resent. Kept in this tab's session storage so a reload
   *  reports the ones it cut off as unconfirmed (`restoreAddPaneRequests`). */
  addPaneRequests: Record<string, AddPaneRequest>;
  /** What each OMP terminal tab reports about autopilot, by
   *  `paneAutopilotKey(sessionId, paneId)`, for every attached session.
   *  Pruned with the roster and dropped with the socket. A tab with no entry
   *  reads as not reported, never as off. */
  paneAutopilot: Record<string, PaneAutopilotEntry>;
  /** Autopilot requests by request id, for every session: waiting for their
   *  receipt, accepted until the tab reports, or refused or unconfirmed until
   *  dismissed. Never resent. */
  autopilotRequests: Record<string, AutopilotRequest>;
  /** Each attached session's project's saved autopilot prompts, as its
   *  primary instance last reported them (`project_autopilot_prompts`). Held
   *  only when the server negotiated saved prompts, dropped with the socket
   *  and replayed on attach. A session with no entry has not reported. */
  projectAutopilotPrompts: Record<string, ProjectAutopilotPrompts>;
  /** Changes to saved prompts by request id: waiting for their receipt, or
   *  settled. Kept settled so the dialog can say what became of its last one.
   *  Never resent. */
  autopilotPromptRequests: Record<string, AutopilotPromptsRequest>;
  /** What this person may see of each machine's named Codex instances, by
   *  machine id, as the server last sent it (`codex_instances`). In memory
   *  only: a view can carry a one-time code. A machine without an entry has
   *  sent no view, which is neither "no access" nor "no instances"; see
   *  `lib/codexInstances.ts`. A dropped connection keeps the views, so a code
   *  stays on the screen of a phone that lost its connection; the next one
   *  starts without them, and the server sends them again. */
  codexInstances: CodexInstancesByMachine;
  /** Changes to Codex instances by request id: waiting for their receipt, or
   *  settled until dismissed. Never resent. */
  codexInstanceRequests: Record<string, CodexInstanceRequest>;

  // Messages (single pane mode / fallback)
  messages: Message[];
  hasMoreMessages: boolean;
  isLoadingMore: boolean;

  // Dynamic pane state
  isDualPane: boolean;
  paneConfigs: PaneConfig[];
  /**
   * Whether an authoritative pane roster has arrived for the current session.
   *
   * `paneConfigs.length === 0` cannot answer this on its own, and the two
   * cases need opposite handling: before a roster arrives the UI falls back to
   * synthesizing tabs from message history, whereas a roster that arrived and
   * is empty means the project genuinely has no panes and must show the
   * empty state. Conflating them made closing the last pane resurrect a ghost
   * tab from old messages — and, being the only tab, one that could not be
   * closed again.
   */
  paneListReceived: boolean;
  paneMessages: Record<string, Message[]>;
  paneHasMore: Record<string, boolean>;
  paneStatuses: Record<string, string | null>;
  workingPanesBySession: Map<string, Set<number>>;
  paneModes: Record<string, PaneType>;
  paneWorkSummaries: Record<string, PaneWorkSummaryCache>;
  pausedPanes: number[]; // pane_ids that are paused
  loadingMorePane: number | null;

  // tool_use_id -> answers map. The AskUserQuestionCard reads this so the
  // form flips to the read-only submitted state immediately after the user
  // clicks Submit, instead of waiting for the round-trip tool_result.
  answeredQuestions: Map<string, Record<string, string>>;
  ompQuestions: Map<string, OmpQuestionState>;

  // Transient toast notifications surfaced at the top of the viewport.
  // Auto-dismiss is the Toaster component's job (timer on mount).
  toasts: Toast[];

  // Per-session message snapshot keyed by session_id. Lets tab switches
  // restore the last-seen messages instantly while we re-fetch fresh data
  // from the server in the background. Snapshots are written on
  // attachSession just before swapping to a new session.
  sessionCache: Map<string, SessionCacheEntry>;

  // Sessions that have received `stream_message`/`user_input` events
  // while the user wasn't viewing them — used to drive the "new
  // activity" indicator in the sidebar. Cleared when the user attaches
  // to that session.
  unreadSessions: Set<string>;

  // Reconnect catchup: per-session high-water mark of server `created_at`
  // values seen via stream_message. After a WS drop we ask the server for
  // `after_created_at = sessionLastCreatedAt[sid]` so the missing tail gets
  // appended to live state instead of being silently dropped when
  // `route_to_web` couldn't reach the disconnected old connection_id.
  sessionLastCreatedAt: Map<string, string>;

  /// Per-pane "first fetch in flight" set. The attach response no
  /// longer carries every pane's tail (lazy-load mode) — each tab
  /// fetches its own messages on first open via
  /// `loadPaneMessagesIfNeeded`. Tracking in-flight prevents
  /// double-fetch when the user clicks the same tab twice quickly
  /// or when React effects re-fire.
  paneLoadingInitial: Set<number>;

  /// Per-pane watermark map (sessionId → paneId → server created_at).
  /// Used to derive `sessionLastCreatedAt[sid]` as the MIN across
  /// panes — that's the only safe catchup point. If a fast pane (e.g.
  /// the Tech Lead deadloop) keeps streaming, its created_at would
  /// dominate a session-wide MAX and a `after_created_at=MAX` catchup
  /// query would return nothing for slower panes whose last message
  /// is hours behind. The MIN semantics means catchup fetches all
  /// messages since the slowest pane last spoke — the client dedupes
  /// by id, so the extra payload is harmless.
  paneLastCreatedAt: Map<string, Map<number, string>>;

  // Frozen pre-reconnect watermark, snapshotted from `sessionLastCreatedAt`
  // the moment the WS reauthenticates. Catchup uses this in preference to
  // the live watermark so that a stream_message that arrives between
  // reconnect and the user clicking a background tab can't advance the
  // watermark past the disconnect-window messages still sitting on disk.
  // Cleared per-session once that session's catchup reply lands.
  reconnectWatermarks: Map<string, string>;

  /// Outgoing sends the server hasn't acked yet (no `user_input` echo
  /// received). Persisted to localStorage so a page refresh doesn't
  /// lose the typed input. Replayed on every WS authenticate.
  /// Removed when the matching `user_input` arrives.
  pendingSends: PendingSend[];
  // Provider acknowledgements, separate from the server's forwarding echoes.
  // Persist for recovery, but never replay these PTY writes on reconnect.
  pendingTerminalDeliveries: PendingDelivery[];
  dismissTerminalDelivery: (id: string) => void;

  /// Persisted queue of AskUserQuestion answers waiting for claude to
  /// actually process them. Replayed on every WS authenticate so a
  /// dropped submission (silently-stale WS, server rejected forward,
  /// CLI wasn't attached) eventually lands. Removed when the answered
  /// tool_result arrives with the {answers} payload in its
  /// tool_use_result.
  pendingAnswers: PendingAnswer[];

  /// Persisted queue of pane-label renames waiting for the CLI to ack
  /// (next PaneList arrives with the matching label). Prevents "reboot
  /// lost my rename" when the update_pane_label WS frame is dropped
  /// silently.
  pendingLabels: PendingLabel[];



  // Legacy compat (derived from dynamic state)
  deadloopMessages: Message[];
  interactiveMessages: Message[];
  hasMoreDeadloop: boolean;
  hasMoreInteractive: boolean;
  isDeadloopPaused: boolean;
  interactiveStatus: string | null;
  deadloopStatus: string | null;

  // Usage limits per CLI client
  usageLimits: Map<string, UsageLimitsByProvider>;

  // Daemon-reported machines
  machines: MachineWithProjects[];
  // An empty live inventory is authoritative, not a missing bootstrap.
  machineListReceived: boolean;

  // Auth actions
  login: (
    token: string,
    userId: string,
    userEmail: string,
    accountStatus?: "active" | "suspended",
  ) => void;
  setUserEmail: (userEmail: string) => void;
  setClusterIdentity: (
    userEmail: string,
    accountStatus: "active" | "suspended",
  ) => void;
  logout: () => void;

  // Actions
  connect: () => void;
  disconnect: () => void;
  sendMessage: (text: string) => void;
  addMessage: (message: Message) => void;
  approve: (toolCallId: string) => void;
  reject: (toolCallId: string) => void;
  answerQuestion: (toolUseId: string, answers: Record<string, string>) => void;
  answerOmpQuestion: (request: AnswerOmpQuestionRequest) => void;
  showToast: (message: string, kind?: ToastKind) => void;
  dismissToast: (id: string) => void;
  clearMessages: () => void;
  startSession: (cliClientId?: string) => void;
  attachSession: (sessionId: string, forceReload?: boolean) => void;
  pendingSessionAttachment: {
    sessionId: string;
    forceReload: boolean;
    requestedFromSessionId: string | null;
  } | null;
  /** Commit a server-confirmed attachment. Kept separate from the request so
   * cached/persisted navigation cannot move ahead of authorization. */
  commitSessionAttachment: (
    sessionId: string,
    hasActiveClient: boolean,
    forceReload?: boolean,
  ) => void;
  /** A pane to open once its session is attached, for entry points that name an
   *  agent rather than a project. The tab preference is keyed by CLI client,
   *  which a caller cannot know before attaching, so the intent is carried here
   *  and consumed by the tab view. */
  pendingPaneSelection: { sessionId: string; paneId: number } | null;
  openSessionPane: (sessionId: string, paneId: number) => void;
  clearPendingPaneSelection: () => void;
  /** Remove all browser-side projections for a project after access loss.
   *  `deleted`: the server reported the project deleted. A deletion this
   *  window started (`deletingProjects`) is known as one without it. */
  forgetProject: (projectId: string, options?: { deleted?: boolean }) => void;
  /** Projects whose deletion this window asked the server for and that are
   *  not forgotten yet. The server refuses everything sent for a project
   *  that is being deleted, so no terminal frame is sent for one: the
   *  terminal of the tab on screen would otherwise have each resize answered
   *  with "Access denied". */
  deletingProjects: Record<string, true>;
  /** Called by the Delete project dialog: `true` as its one request goes
   *  out, `false` when the server did not accept it. */
  setProjectDeleting: (projectId: string, deleting: boolean) => void;
  /** The project this window was showing when it was deleted. The workspace
   *  is left then (no session is selected), and says which project is gone
   *  instead of reading like an empty one. `null` once another project is
   *  shown, and after leaving a project for any other reason. */
  departedProject: { projectId: string; name?: string } | null;
  /** How many times each project was forgotten since the page loaded: the
   *  server reported it deleted, or this account's access to it ended. A
   *  page that keeps a project list of its own, loaded over HTTP, watches its
   *  project's count to learn that the list is out of date. */
  projectForgets: Record<string, number>;
  refreshCliClients: () => void;
  listMachines: () => void;
  /** Open the project: the server records it open and starts it on every
   *  machine that owns its tabs, or on `machineId` when none does. Also the
   *  retry for a machine of an open project that is not running it. Sent
   *  once and never resent; the state the server reports afterwards is the answer. Returns
   *  whether the request was sent: nothing is sent while the socket is not
   *  open. */
  openProject: (machineId: string, projectId: string) => boolean;
  /** Close the project: the server records it closed and stops its agents
   *  on every machine. Nothing is deleted. Sent once and never resent.
   *  Returns whether the request was sent. */
  closeProject: (machineId: string, projectId: string) => boolean;
  /** Drop a stopped machine's tabs from the project roster after the owner
   *  confirms. The server refuses while that machine runs the project, and
   *  the tabs come back if it runs the project again. Returns whether the
   *  request was sent; the next pane list is the confirmation. */
  forgetMachinePanes: (sessionId: string, machineId: string) => boolean;
  createProjectInstance: (
    machineId: string,
    gitRemote: string,
    instanceName: string,
    branch: string,
    cloneUrl?: string,
    basePath?: string,
    clusterOwnerUserId?: string,
  ) => boolean;
  registerLocalProject: (machineId: string, path: string, clusterOwnerUserId?: string) => string;
  dismissCreationOperation: (requestId: string) => void;
  /** Returns whether the request was sent: nothing is sent, and nothing
   *  changes here, while the socket is not open. */
  setMachineDeepseekConfig: (
    machineId: string,
    apiKey?: string,
    clearApiKey?: boolean,
  ) => boolean;
  listSessions: () => void;
  loadSessionMessages: (sessionId: string) => void;
  /** Fetch a bounded newest slice across every pane without resetting the
   *  current attachment. Used by the mobile activity timeline. */
  loadSessionActivity: (sessionId: string) => void;
  loadMoreMessages: (pane?: PaneType | number) => void;
  /** Lazy-load mode: fetch this pane's messages on first tab activation
   *  if we haven't already. Server's attach reply doesn't ship every
   *  pane's tail anymore; this action requests only the active pane
   *  via `get_session_messages` with `pane_id`. No-op if the pane is
   *  already loaded or a fetch is in flight. */
  loadPaneMessagesIfNeeded: (paneId: number) => void;
  /** Re-fetch a pane's newest contiguous slice and reconcile it as a
   *  sliding window (overwrites the recent range, keeps older history) so a
   *  reconnect/reload heals any hole left below the catchup watermark. */
  refreshPaneWindow: (paneId: number, limit?: number) => void;
  listPaneWorkSummaries: (
    sessionId: string,
    paneId: number,
    includeCurrent?: boolean,
  ) => boolean;
  refreshPaneWorkSummary: (
    sessionId: string,
    paneId: number,
    windowStart?: string,
  ) => boolean;
  prependMessages: (messages: Message[], hasMore: boolean) => void;
  sendMessageToPane: (text: string, pane: PaneType | number) => { success: boolean; error?: string };
  addMessageToPane: (message: Message, pane: PaneType | number) => void;
  startAutoRefresh: () => void;
  stopAutoRefresh: () => void;
  pausePane: (paneId: number) => void;
  resumePane: (paneId: number) => void;
  rebootPane: (paneId: number) => void;
  addPane: (
    provider: string,
    mode: string,
    label?: string,
    prompt?: string,
    model?: string,
    isolatedWorktree?: boolean,
    initialRole?: {
      role?: string;
      goal?: string;
      backstory?: string;
      planReviewMode?: PlanReviewMode;
    },
    managed?: boolean,
    kind?: PaneKind,
    /** Machine whose instance runs the tab; absent = the primary. Needs a
     *  server that negotiated `project_instances_v1`. A registered machine
     *  that is not running the project is started first. */
    machineId?: string,
    /** See `AddPaneSpec.codexInstance`. */
    codexInstance?: string,
  ) => { success: boolean; error?: string; requestId?: string };
  /** Clone the project onto an owned machine as another instance of it, then
   *  add a tab there: one launch in `addPaneRequests`, going cloning →
   *  pending → starting → routed or failed. */
  cloneAndAddPane: (
    target: CloneAndAddPaneTarget,
    pane: AddPaneSpec,
  ) => { success: boolean; error?: string; requestId?: string };
  /** Forget a launch that is no longer in flight. */
  dismissAddPaneRequest: (requestId: string) => void;
  removePane: (paneId: number, cleanupAction?: PaneCleanupAction) => void;
  updatePaneLabel: (paneId: number, label: string) => void;
  updatePaneEffort: (paneId: number, effort: string | null) => void;
  /** Switch a pane's agent backend (provider + model). Pass `provider`
   *  to swap the underlying CLI (claude / codex / cursor-agent /
   *  opencode); pass `null` to keep current. Pass
   *  `model` to set / `null` to clear back to the provider's default.
   *  Kills the current agent child + respawns the worker on a fresh
   *  session id; chat history stays visible client-side but is NOT
   *  in the new agent's prompt. */
  updatePaneModel: (
    paneId: number,
    model: string | null,
    provider?: string | null,
  ) => void;
  interruptPane: (paneId: number) => void;
  /** Start, pause, resume or stop autopilot on one OMP terminal tab. Sent
   *  once and tracked in `autopilotRequests` until its receipt; refused here,
   *  with nothing queued, while the page is offline or the server has no
   *  autopilot. */
  controlPaneAutopilot: (
    sessionId: string,
    paneId: number,
    action: AutopilotAction,
  ) => { success: boolean; error?: string; requestId?: string };
  /** Forget a request that is no longer in flight. */
  dismissAutopilotRequest: (requestId: string) => void;
  /** Save, replace or delete one of a project's saved autopilot prompts, or
   *  set or clear its default. One `update_autopilot_prompts` is sent and
   *  tracked in `autopilotPromptRequests` until its receipt; nothing is sent
   *  while the page is offline or the server has no saved prompts, and
   *  nothing is ever sent again. It touches no tab and no autopilot. */
  updateAutopilotPrompts: (
    sessionId: string,
    change: AutopilotPromptChange,
  ) => { success: boolean; error?: string; requestId?: string };
  /** Add, rename, delete, sign in to or sign out one of a machine's named
   *  Codex instances. `success` says whether one `change_codex_instance` was
   *  sent; it is then tracked in `codexInstanceRequests` until its receipt.
   *  `sessionId` is the session through which this person reaches the machine:
   *  someone with a project share only must name one. A sign-in carries the
   *  version of the notice the person was shown. Nothing is queued while the
   *  page is offline, and nothing is ever sent again. */
  changeCodexInstance: (
    machineId: string,
    sessionId: string | null | undefined,
    action: CodexInstanceAction,
  ) => { success: boolean; error?: string; requestId?: string };
  /** Forget a request that is no longer in flight. */
  dismissCodexInstanceRequest: (requestId: string) => void;
  reorderPanes: (paneIds: number[]) => void;
  /** Reboot the CLI of one of the project's instances; absent = the
   *  primary's. A daemon runs every project on its machine, so this restarts
   *  them all there. */
  rebootCli: (machineId?: string) => string | null;
  /// Reboot the daemon on a machine, targeted by machine id.
  rebootDaemon: (machineId: string) => void;
  /// Reboot every supplied machine daemon through the same per-machine,
  /// server-authorized route, with one aggregate notification.
  rebootDaemons: (machineIds: string[]) => void;
  requestPaneDiff: (paneId: number) => void;
  paneDiffs: Record<number, PaneDiff>;
  createPanePr: (paneId: number) => void;
  /** Per-session usage stats (prompts/tokens/cost) for the Overview panel,
   *  keyed by session_id. Pushed live and replayed on attach. */
  usageStats: Record<string, ProjectUsageStats>;
  /** Tech-Lead autonomy flags per session, mirrored from the CLI's
   *  `.apas` poller. Toggled from the Overview. */
  projectFlags: Record<
    string,
    {
      autoApproveTodos: boolean;
      autoMergePrs: boolean;
      teamEnabled: boolean;
      /** `<kind>:<provider>` keys this project refuses to create. Empty means
       *  everything is allowed — a deny list, so an older CLI that doesn't
       *  send the field reads as "no restrictions" rather than "no tabs". */
      disallowedTabTypes: string[];
    }
  >;
  /** Server-authoritative effective policy per attached session. */
  projectPolicies: Record<string, EffectiveProjectPolicy>;
  /** Clone placeholders and retained local-registration progress/results. */
  pendingInstances: Record<string, CreationOperation>;
  /** Push new Tech-Lead autonomy flags to the CLI. */
  updateProjectFlags: (flags: {
    autoApproveTodos: boolean;
    autoMergePrs: boolean;
    teamEnabled: boolean;
    disallowedTabTypes: string[];
  }) => void;
  updatePaneRole: (paneId: number, role?: string, goal?: string, backstory?: string) => void;
  /** Scratchpad records keyed by server session id. `teamRecords` is the
   *  active-session projection retained for existing components/tests. */
  teamRecordsBySession: Map<string, TeamRecord[]>;
  teamRecords: TeamRecord[];
  planReviewPending: PlanReviewPendingItem[];
  answerPlanReview: (toolUseId: string, approve: boolean) => void;
  updatePaneReviewMode: (paneId: number, mode: PlanReviewMode) => void;
  /** v3.2 — flip a worker between autonomous and manual modes. */
  updatePaneManualMode: (paneId: number, manualMode: boolean) => void;

  /** Terminal panes (PaneKind "terminal"). Frames themselves arrive via
   *  terminalBus, not through store state — see that module for why. */
  attachTerminal: (paneId: number) => void;
  sendTerminalInput: (paneId: number, data: string) => void;
  /** Submit a loggable chat message to a terminal-hosted agent. Raw terminal
   *  keystrokes stay on sendTerminalInput and are never added to history.
   *  A sent message's `sendId` is its `client_msg_id`: its entry in
   *  `pendingTerminalDeliveries` until the transcript records it. */
  sendTerminalConversationMessage: (paneId: number, text: string) => { success: boolean; error?: string; sendId?: string };
  sendTerminalResize: (paneId: number, cols: number, rows: number) => void;

}

export interface PaneDiff {
  branch?: string;
  base?: string;
  diff?: string;
  error?: string;
  fetchedAt: number;
}

export interface TeamRecord {
  ts: string;
  pane_id?: number;
  tags: string[];
  kind: string;
  body: string;
}

export function selectActiveTeamRecords(state: {
  sessionId: string | null;
  teamRecordsBySession: Map<string, TeamRecord[]>;
  teamRecords: TeamRecord[];
}): TeamRecord[] {
  if (!state.sessionId) return state.teamRecords;
  return state.teamRecordsBySession.get(state.sessionId) ?? state.teamRecords;
}

export type PlanReviewMode = "always" | "risky_only" | "never";

export interface PlanReviewPendingItem {
  paneId: number;
  toolUseId: string;
  toolName: string;
  input: unknown;
  arrivedAt: number;
}

const CLI_LIFECYCLE_TIMEOUT_MS = 185_000;

function isTerminalLifecyclePhase(phase: CliLifecyclePhase): boolean {
  return phase === "succeeded" || phase === "failed" || phase === "timed_out";
}

function lifecycleMachineKey(machineId: string | null | undefined): string {
  return machineId || LEGACY_MACHINE_KEY;
}

/**
 * The lifecycle inventory of one instance: `machineId`'s, or with none the
 * primary's, which is where a request naming no machine goes. An older server
 * names no machine at all, so its inventory sits under the legacy key.
 */
export function selectCliLifecycleInventory(
  state: Pick<AppState, "cliLifecycleInventories" | "sessions" | "sessionInstances">,
  sessionId: string | null | undefined,
  machineId?: string,
): CliLifecycleInventory | undefined {
  if (!sessionId) return undefined;
  const bySession = state.cliLifecycleInventories[sessionId];
  if (!bySession) return undefined;
  if (machineId) return bySession[machineId];
  const primary = primaryInstance(selectSessionInstances(state, sessionId));
  if (primary) {
    return bySession[lifecycleMachineKey(primary.machineId)] ?? bySession[LEGACY_MACHINE_KEY];
  }
  if (bySession[LEGACY_MACHINE_KEY]) return bySession[LEGACY_MACHINE_KEY];
  // Nothing says which instance is primary yet; one instance is unambiguous.
  const inventories = Object.values(bySession);
  return inventories.length === 1 ? inventories[0] : undefined;
}

function sendCliLifecycleRequest(
  get: () => AppState,
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  operation: CliLifecycleOperation,
  machineId?: string,
): string | null {
  const { ws, sessionId, showToast } = get();
  if (!sessionId) {
    showToast("Select a project before using CLI lifecycle controls", "error");
    return null;
  }
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    showToast("Not connected — manage the CLI manually on the project host", "error");
    return null;
  }
  const inventory = selectCliLifecycleInventory(get(), sessionId, machineId);
  if (!inventory) {
    showToast(
      "This project CLI is too old for safe lifecycle controls. Upgrade it on the project host.",
      "error",
    );
    return null;
  }

  const requestId = generateId();
  const now = Date.now();
  const optimistic: CliLifecycleStatus = {
    sessionId,
    requestId,
    machineId,
    operation,
    phase: "accepted",
    message: "Requesting a full CLI reboot",
    inventory,
    startedAt: now,
    updatedAt: now,
  };
  set((state) => ({
    cliLifecycleOperations: {
      ...state.cliLifecycleOperations,
      [requestId]: optimistic,
    },
    cliLifecycleLatestBySession: {
      ...state.cliLifecycleLatestBySession,
      [sessionId]: requestId,
    },
  }));

  try {
    ws.send(JSON.stringify({
      type: "cli_lifecycle_request",
      session_id: sessionId,
      request_id: requestId,
      operation,
      machine_id: machineId || undefined,
    }));
  } catch {
    set((state) => ({
      cliLifecycleOperations: {
        ...state.cliLifecycleOperations,
        [requestId]: {
          ...optimistic,
          phase: "failed",
          message: "The lifecycle request could not be sent. Manage the CLI manually on the project host.",
          updatedAt: Date.now(),
        },
      },
    }));
    showToast("The lifecycle request could not be sent", "error");
    return requestId;
  }

  const timeout = setTimeout(() => {
    const current = get().cliLifecycleOperations[requestId];
    if (!current || isTerminalLifecyclePhase(current.phase)) return;
    set((state) => ({
      cliLifecycleOperations: {
        ...state.cliLifecycleOperations,
        [requestId]: {
          ...current,
          phase: "timed_out",
          message: "The operation timed out. Check the project host and restart the CLI manually if needed.",
          updatedAt: Date.now(),
        },
      },
    }));
    get().showToast("CLI lifecycle operation timed out", "error");
  }, CLI_LIFECYCLE_TIMEOUT_MS);
  // Node-based component tests should not stay alive solely for this UI timer.
  (timeout as unknown as { unref?: () => void }).unref?.();
  return requestId;
}

type StoreSet = (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void;

/**
 * Each socket `connect()` opens gets a generation. A launch records the one it
 * was sent on, so the late close of a socket that was already replaced cannot
 * mark launches sent on its successor unconfirmed.
 */
let wsGeneration = 0;

// How long a correlated launch waits for each answer before it is reported
// unconfirmed (and never resent). The server answers an `add_pane` at once;
// it bounds starting a machine's instance at 90 s; cloning a large repository
// can take minutes.
const ADD_PANE_ANSWER_TIMEOUT_MS = 30_000;
const ADD_PANE_START_TIMEOUT_MS = 150_000;
const ADD_PANE_CLONE_TIMEOUT_MS = 15 * 60_000;
// `routed` is delivery, not creation: the tab exists once its instance lists
// it. A routed launch is dropped when that happens, or after this long if the
// instance never lists it (the instance reports its own refusal).
const ADD_PANE_ROUTED_SETTLE_MS = 30_000;

const IN_FLIGHT_ADD_PANE_STATUSES = new Set<AddPaneRequestStatus>(["cloning", "pending", "starting"]);
const addPaneTimers = new Map<string, ReturnType<typeof setTimeout>>();
const addPaneGenerations = new Map<string, number>();
/** What a clone and add sends once its clone is confirmed. */
const pendingCloneAdds = new Map<string, { joinProjectId: string; spec: AddPaneSpec }>();

function clearAddPaneTimer(requestId: string) {
  const timer = addPaneTimers.get(requestId);
  if (timer) clearTimeout(timer);
  addPaneTimers.delete(requestId);
}

function scheduleAddPaneTimer(requestId: string, delayMs: number, onExpire: () => void) {
  clearAddPaneTimer(requestId);
  const timer = setTimeout(() => {
    addPaneTimers.delete(requestId);
    onExpire();
  }, delayMs);
  // Node-based component tests should not stay alive solely for this UI timer.
  (timer as unknown as { unref?: () => void }).unref?.();
  addPaneTimers.set(requestId, timer);
}

function releaseAddPaneRequest(requestId: string) {
  clearAddPaneTimer(requestId);
  addPaneGenerations.delete(requestId);
  pendingCloneAdds.delete(requestId);
}

/**
 * Whether the project of the session on screen is one whose deletion this
 * window started (`deletingProjects`). The server refuses whatever is sent
 * for such a project, so its terminal frames are not sent.
 */
function sessionProjectIsBeingDeleted(
  state: Pick<AppState, "sessionId" | "sessions" | "deletingProjects">,
): boolean {
  const { sessionId } = state;
  if (!sessionId) return false;
  const projectId = state.sessions.find((session) => session.id === sessionId)?.projectId ?? sessionId;
  return state.deletingProjects[projectId] === true;
}

function withoutAddPaneRequests(
  requests: Record<string, AddPaneRequest>,
  drop: (request: AddPaneRequest) => boolean,
): Record<string, AddPaneRequest> {
  let changed = false;
  const kept: Record<string, AddPaneRequest> = {};
  for (const [id, request] of Object.entries(requests)) {
    if (drop(request)) {
      releaseAddPaneRequest(id);
      changed = true;
    } else {
      kept[id] = request;
    }
  }
  return changed ? kept : requests;
}

function patchAddPaneRequest(set: StoreSet, requestId: string, patch: Partial<AddPaneRequest>) {
  set((state) => {
    const current = state.addPaneRequests[requestId];
    if (!current) return {};
    return {
      addPaneRequests: {
        ...state.addPaneRequests,
        [requestId]: { ...current, ...patch, updatedAt: Date.now() },
      },
    };
  });
}

function addPaneHostLabel(request: Pick<AddPaneRequest, "hostname">): string {
  return request.hostname || "the project host";
}

function unconfirmedAddPaneMessage(request: AddPaneRequest, cause: "connection" | "timeout"): string {
  const host = addPaneHostLabel(request);
  if (request.status === "cloning") {
    return cause === "connection"
      ? `Connection lost before the clone onto ${host} was confirmed. The checkout may exist there without a tab. Nothing was resent; check the Machines page before trying again.`
      : `${host} did not confirm the clone in time. The checkout may exist there without a tab. Nothing was resent; check the Machines page before trying again.`;
  }
  if (cause === "connection") {
    return "Connection lost before the server confirmed this tab. It was not resent; check the tab bar before trying again.";
  }
  return request.status === "starting"
    ? `${host} did not confirm starting this project in time. The tab was not resent; check the tab bar before trying again.`
    : "The server did not confirm this tab. It was not resent; check the tab bar before trying again.";
}

/** Report in-flight launches as unconfirmed. Their answers can no longer
 *  arrive: the server sends them only to the connection that asked. */
function markAddPaneRequestsUnconfirmed(
  set: StoreSet,
  get: () => AppState,
  shouldMark: (request: AddPaneRequest, generation: number | undefined) => boolean,
) {
  let marked = 0;
  set((state) => {
    let changed = false;
    const next = { ...state.addPaneRequests };
    for (const [id, request] of Object.entries(state.addPaneRequests)) {
      if (!IN_FLIGHT_ADD_PANE_STATUSES.has(request.status)) continue;
      if (!shouldMark(request, addPaneGenerations.get(id))) continue;
      clearAddPaneTimer(id);
      next[id] = {
        ...request,
        status: "unconfirmed",
        error: unconfirmedAddPaneMessage(request, "connection"),
        updatedAt: Date.now(),
      };
      changed = true;
      marked += 1;
    }
    return changed ? { addPaneRequests: next } : {};
  });
  if (marked > 0) {
    get().showToast(
      marked === 1
        ? "A new tab was not confirmed before the connection dropped. It was not resent."
        : `${marked} new tabs were not confirmed before the connection dropped. They were not resent.`,
      "error",
    );
  }
}

function expireAddPaneRequest(
  set: StoreSet,
  get: () => AppState,
  requestId: string,
  status: AddPaneRequestStatus,
) {
  const request = get().addPaneRequests[requestId];
  if (!request || request.status !== status) return;
  const message = unconfirmedAddPaneMessage(request, "timeout");
  patchAddPaneRequest(set, requestId, { status: "unconfirmed", error: message });
  get().showToast(message, "error");
}

function failAddPaneRequest(set: StoreSet, get: () => AppState, requestId: string, error: string) {
  clearAddPaneTimer(requestId);
  pendingCloneAdds.delete(requestId);
  patchAddPaneRequest(set, requestId, { status: "failed", error });
  get().showToast(error, "error");
}

// How long an autopilot request waits for its receipt before it is reported
// as not confirmed. The server answers within five seconds, with "uncertain"
// when the tab's machine has not answered it.
const AUTOPILOT_RECEIPT_TIMEOUT_MS = 15_000;
// A receipt is not the state: the tab applies an accepted request within a
// second, and its machine relays the new state within a few more. The
// accepted request is dropped when that state arrives, or after this long.
const AUTOPILOT_ACCEPTED_SETTLE_MS = 6_000;
const autopilotRequestTimers = new Map<string, ReturnType<typeof setTimeout>>();
/** The socket generation each autopilot request was sent on (`wsGeneration`). */
const autopilotRequestGenerations = new Map<string, number>();

function clearAutopilotRequestTimer(requestId: string) {
  const timer = autopilotRequestTimers.get(requestId);
  if (timer) clearTimeout(timer);
  autopilotRequestTimers.delete(requestId);
}

function scheduleAutopilotRequestTimer(requestId: string, delayMs: number, onExpire: () => void) {
  clearAutopilotRequestTimer(requestId);
  const timer = setTimeout(() => {
    autopilotRequestTimers.delete(requestId);
    onExpire();
  }, delayMs);
  // Node-based component tests should not stay alive solely for this UI timer.
  (timer as unknown as { unref?: () => void }).unref?.();
  autopilotRequestTimers.set(requestId, timer);
}

function withoutAutopilotRequests(
  requests: Record<string, AutopilotRequest>,
  drop: (request: AutopilotRequest) => boolean,
): Record<string, AutopilotRequest> {
  let changed = false;
  const kept: Record<string, AutopilotRequest> = {};
  for (const [id, request] of Object.entries(requests)) {
    if (drop(request)) {
      clearAutopilotRequestTimer(id);
      autopilotRequestGenerations.delete(id);
      changed = true;
    } else {
      kept[id] = request;
    }
  }
  return changed ? kept : requests;
}

/** Report requests whose receipt can no longer be relied on. They are kept
 *  visible and never sent again. */
function markAutopilotRequestsUnconfirmed(
  set: StoreSet,
  cause: NonNullable<AutopilotRequest["cause"]>,
  shouldMark: (request: AutopilotRequest) => boolean,
) {
  set((state) => {
    let changed = false;
    const next = { ...state.autopilotRequests };
    for (const [id, request] of Object.entries(state.autopilotRequests)) {
      if (!shouldMark(request)) continue;
      clearAutopilotRequestTimer(id);
      next[id] = { ...request, status: "unconfirmed", cause, reason: undefined };
      changed = true;
    }
    return changed ? { autopilotRequests: next } : {};
  });
}

/** Apply a `pane_autopilot_receipt`. It answers one request and says only
 *  whether the tab took it; the displayed state changes when the tab reports.
 *  A receipt for a request that already has its answer is ignored. */
function applyAutopilotReceipt(data: Record<string, unknown>, set: StoreSet, get: () => AppState) {
  const requestId = data.request_id;
  if (typeof requestId !== "string") return;
  const request = get().autopilotRequests[requestId];
  if (!request || request.sessionId !== data.session_id || request.paneId !== data.pane_id) return;
  // A late receipt still settles a request that timed out here.
  if (request.status !== "pending" && request.status !== "unconfirmed") return;
  clearAutopilotRequestTimer(requestId);
  const reason = typeof data.reason === "string" && data.reason.trim() ? data.reason : undefined;
  const settled: AutopilotRequest = data.outcome === "accepted"
    ? { ...request, status: "accepted", cause: undefined, reason: undefined }
    : data.outcome === "refused"
      ? { ...request, status: "refused", cause: undefined, reason }
      : { ...request, status: "unconfirmed", cause: "uncertain", reason: undefined };
  set((state) => state.autopilotRequests[requestId]
    ? { autopilotRequests: { ...state.autopilotRequests, [requestId]: settled } }
    : {});
  if (settled.status === "accepted") {
    scheduleAutopilotRequestTimer(requestId, AUTOPILOT_ACCEPTED_SETTLE_MS, () => {
      set((state) => {
        const autopilotRequests = withoutAutopilotRequests(state.autopilotRequests, (candidate) =>
          candidate.requestId === requestId && candidate.status === "accepted");
        return autopilotRequests === state.autopilotRequests ? {} : { autopilotRequests };
      });
    });
  } else if (settled.status === "refused") {
    get().showToast(settled.reason ?? "The autopilot request was refused.", "error");
  }
}

/** Forget what is held about tabs the roster no longer lists. Pane ids are
 *  reused, so a later tab must not inherit a closed one's autopilot. */
function pruneAutopilotToRoster(state: AppState, sessionId: string, listedPaneIds: Set<number>): Partial<AppState> {
  const prefix = `${sessionId}/`;
  const kept = Object.fromEntries(Object.entries(state.paneAutopilot).filter(([key]) =>
    !key.startsWith(prefix) || listedPaneIds.has(Number(key.slice(prefix.length)))));
  const autopilotRequests = withoutAutopilotRequests(state.autopilotRequests, (request) =>
    request.sessionId === sessionId && !listedPaneIds.has(request.paneId));
  return {
    ...(Object.keys(kept).length === Object.keys(state.paneAutopilot).length ? {} : { paneAutopilot: kept }),
    ...(autopilotRequests === state.autopilotRequests ? {} : { autopilotRequests }),
  };
}

/** Forget every autopilot state and request of the given sessions, and their
 *  projects' saved prompts. */
function withoutAutopilotOfSessions(
  state: AppState,
  sessionIds: Set<string>,
): Pick<AppState, "paneAutopilot" | "autopilotRequests" | "projectAutopilotPrompts" | "autopilotPromptRequests"> {
  return {
    projectAutopilotPrompts: Object.fromEntries(Object.entries(state.projectAutopilotPrompts).filter(([sessionId]) =>
      !sessionIds.has(sessionId))),
    autopilotPromptRequests: withoutAutopilotPromptRequests(state.autopilotPromptRequests, (request) =>
      sessionIds.has(request.sessionId)),
    paneAutopilot: Object.fromEntries(Object.entries(state.paneAutopilot).filter(([key]) =>
      !sessionIds.has(key.slice(0, key.lastIndexOf("/"))))),
    autopilotRequests: withoutAutopilotRequests(state.autopilotRequests, (request) =>
      sessionIds.has(request.sessionId)),
  };
}

// A change to saved prompts waits as long as an autopilot request for its
// receipt: the server answers within five seconds, with "uncertain" when the
// project's machine has not answered it.
const AUTOPILOT_PROMPTS_RECEIPT_TIMEOUT_MS = AUTOPILOT_RECEIPT_TIMEOUT_MS;
const autopilotPromptRequestTimers = new Map<string, ReturnType<typeof setTimeout>>();
/** The socket generation each saved-prompt request was sent on. */
const autopilotPromptRequestGenerations = new Map<string, number>();

function clearAutopilotPromptRequestTimer(requestId: string) {
  const timer = autopilotPromptRequestTimers.get(requestId);
  if (timer) clearTimeout(timer);
  autopilotPromptRequestTimers.delete(requestId);
}

function withoutAutopilotPromptRequests(
  requests: Record<string, AutopilotPromptsRequest>,
  drop: (request: AutopilotPromptsRequest) => boolean,
): Record<string, AutopilotPromptsRequest> {
  let changed = false;
  const kept: Record<string, AutopilotPromptsRequest> = {};
  for (const [id, request] of Object.entries(requests)) {
    if (drop(request)) {
      clearAutopilotPromptRequestTimer(id);
      autopilotPromptRequestGenerations.delete(id);
      changed = true;
    } else {
      kept[id] = request;
    }
  }
  return changed ? kept : requests;
}

/** Report saved-prompt changes whose receipt can no longer be relied on.
 *  They are never sent again: the change may already be in `.apas`. */
function markAutopilotPromptRequestsUnconfirmed(
  set: StoreSet,
  cause: NonNullable<AutopilotPromptsRequest["cause"]>,
  shouldMark: (request: AutopilotPromptsRequest) => boolean,
) {
  set((state) => {
    let changed = false;
    const next = { ...state.autopilotPromptRequests };
    for (const [id, request] of Object.entries(state.autopilotPromptRequests)) {
      if (!shouldMark(request)) continue;
      clearAutopilotPromptRequestTimer(id);
      next[id] = { ...request, status: "unconfirmed", cause, reason: undefined };
      changed = true;
    }
    return changed ? { autopilotPromptRequests: next } : {};
  });
}

/** Apply an `autopilot_prompts_receipt`: the primary instance's answer to
 *  one change. A late receipt still settles a change reported as not
 *  confirmed; one for a change already answered is ignored. */
function applyAutopilotPromptsReceipt(data: Record<string, unknown>, set: StoreSet, get: () => AppState) {
  const requestId = data.request_id;
  if (typeof requestId !== "string") return;
  const request = get().autopilotPromptRequests[requestId];
  if (!request || request.sessionId !== data.session_id) return;
  if (request.status !== "pending" && request.status !== "unconfirmed") return;
  clearAutopilotPromptRequestTimer(requestId);
  const reason = typeof data.reason === "string" && data.reason.trim() ? data.reason : undefined;
  const settled: AutopilotPromptsRequest = data.outcome === "accepted"
    ? { ...request, status: "saved", cause: undefined, reason: undefined }
    : data.outcome === "refused"
      ? { ...request, status: "refused", cause: undefined, reason }
      : { ...request, status: "unconfirmed", cause: "uncertain", reason: undefined };
  set((state) => state.autopilotPromptRequests[requestId]
    ? { autopilotPromptRequests: { ...state.autopilotPromptRequests, [requestId]: settled } }
    : {});
}

// The server answers a change to a machine's Codex instances within 20
// seconds, for the machine when it has not answered itself.
const CODEX_INSTANCE_RECEIPT_TIMEOUT_MS = 25_000;
const codexInstanceRequestTimers = new Map<string, ReturnType<typeof setTimeout>>();
/** The socket generation each request was sent on. */
const codexInstanceRequestGenerations = new Map<string, number>();
/** Counts the views received; see `CodexMachineView.revision`. */
let codexInstancesRevision = 0;

function clearCodexInstanceRequestTimer(requestId: string) {
  const timer = codexInstanceRequestTimers.get(requestId);
  if (timer) clearTimeout(timer);
  codexInstanceRequestTimers.delete(requestId);
}

function withoutCodexInstanceRequests(
  requests: Record<string, CodexInstanceRequest>,
  drop: (request: CodexInstanceRequest) => boolean,
): Record<string, CodexInstanceRequest> {
  let changed = false;
  const kept: Record<string, CodexInstanceRequest> = {};
  for (const [id, request] of Object.entries(requests)) {
    if (drop(request)) {
      clearCodexInstanceRequestTimer(id);
      codexInstanceRequestGenerations.delete(id);
      changed = true;
    } else {
      kept[id] = request;
    }
  }
  return changed ? kept : requests;
}

/** Everything held about Codex instances is one person's: it goes when they
 *  sign out, and when another account signs in. */
function withoutCodexInstances(
  state: Pick<AppState, "codexInstanceRequests">,
): Pick<AppState, "codexInstances" | "codexInstanceRequests"> {
  return {
    codexInstances: {},
    codexInstanceRequests: withoutCodexInstanceRequests(state.codexInstanceRequests, () => true),
  };
}

/** Report changes whose receipt can no longer be relied on. They are never
 *  sent again: the machine may already have made them. */
function markCodexInstanceRequestsUnconfirmed(
  set: StoreSet,
  cause: NonNullable<CodexInstanceRequest["cause"]>,
  shouldMark: (request: CodexInstanceRequest) => boolean,
) {
  set((state) => {
    let changed = false;
    const next = { ...state.codexInstanceRequests };
    for (const [id, request] of Object.entries(state.codexInstanceRequests)) {
      if (request.status !== "pending" || !shouldMark(request)) continue;
      clearCodexInstanceRequestTimer(id);
      next[id] = { ...request, status: "unconfirmed", cause };
      changed = true;
    }
    return changed ? { codexInstanceRequests: next } : {};
  });
}

/** Apply a `codex_instance_receipt`. It answers this page's own request once:
 *  a late one still settles a change reported as not confirmed. */
function applyCodexInstanceReceipt(data: Record<string, unknown>, set: StoreSet, get: () => AppState) {
  const requestId = data.request_id;
  if (typeof requestId !== "string" || typeof data.accepted !== "boolean") return;
  const request = get().codexInstanceRequests[requestId];
  if (!request || request.machineId !== data.machine_id) return;
  if (request.status !== "pending" && request.status !== "unconfirmed") return;
  clearCodexInstanceRequestTimer(requestId);
  const settled: CodexInstanceRequest = {
    ...request,
    status: data.accepted ? "accepted" : "refused",
    cause: undefined,
    reason: !data.accepted && typeof data.reason === "string" && data.reason.trim() ? data.reason : undefined,
    instanceId: typeof data.instance_id === "string" ? data.instance_id : request.instanceId,
    revisionAtAnswer: codexMachineView(get().codexInstances, request.machineId)?.revision,
  };
  set((state) => state.codexInstanceRequests[requestId]
    ? { codexInstanceRequests: { ...state.codexInstanceRequests, [requestId]: settled } }
    : {});
}

/**
 * The session list does not say which Codex instance a tab runs on, and
 * without it a tab on a named instance would be shown the limits of the
 * machine's Default login. Fill it in from the roster, for a session whose
 * roster this page holds.
 */
function withRosterCodexInstances(
  state: Pick<AppState, "sessionId" | "paneConfigs" | "paneListReceived" | "sessionCache">,
  sessionId: string,
  panes: SessionPaneSummary[] | undefined,
): SessionPaneSummary[] | undefined {
  if (!panes?.some((pane) => pane.provider === "codex" && pane.codex_instance === undefined)) return panes;
  const roster = state.sessionId === sessionId && state.paneListReceived
    ? state.paneConfigs
    : state.sessionCache.get(sessionId)?.paneConfigs;
  if (!roster?.some((pane) => pane.codex_instance)) return panes;
  return panes.map((pane) => {
    if (pane.provider !== "codex" || pane.codex_instance !== undefined) return pane;
    const listed = roster.find((candidate) => candidate.pane_id === pane.pane_id && candidate.provider === "codex");
    return listed?.codex_instance ? { ...pane, codex_instance: listed.codex_instance } : pane;
  });
}

/** Where this browser tab keeps its launches across a reload. Per tab, like
 *  the connection that is the only one ever told a launch's outcome, with one
 *  exception: a browser copies a tab's session storage into a duplicate of
 *  it, so a duplicate starts with launches that the page it copied may still
 *  be carrying out. Nothing restored may therefore claim what that page did
 *  or did not do (`applyCloneAndAddCreated`). */
const ADD_PANE_REQUESTS_KEY = "apas_add_pane_requests";
const ADD_PANE_REQUEST_STATUSES = new Set<AddPaneRequestStatus>([
  "cloning", "pending", "starting", "routed", "failed", "unconfirmed",
]);

function storedAddPaneRequest(value: unknown): AddPaneRequest | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  const text = (key: string): string | undefined =>
    typeof record[key] === "string" && record[key] ? record[key] as string : undefined;
  const { requestId, sessionId, provider, kind, status, startedAt, updatedAt, paneId } = record;
  if (typeof requestId !== "string" || !requestId || typeof sessionId !== "string" || !sessionId
    || typeof provider !== "string" || (kind !== "agent" && kind !== "terminal")
    || typeof status !== "string" || !ADD_PANE_REQUEST_STATUSES.has(status as AddPaneRequestStatus)
    || typeof startedAt !== "number" || !Number.isFinite(startedAt)
    || typeof updatedAt !== "number" || !Number.isFinite(updatedAt)
    || (paneId !== undefined && !Number.isInteger(paneId))) {
    return null;
  }
  return {
    requestId,
    sessionId,
    machineId: text("machineId"),
    hostname: text("hostname"),
    status: status as AddPaneRequestStatus,
    addRequestId: text("addRequestId"),
    cloneRequestId: text("cloneRequestId"),
    provider,
    kind,
    label: text("label"),
    paneId: paneId as number | undefined,
    error: text("error"),
    startedAt,
    updatedAt,
  };
}

/**
 * The launches a reloaded tab had before it reloaded. Their answers went
 * only to the connection the reload ended, so one still in flight can no
 * longer be confirmed: it comes back unconfirmed, as after a dropped
 * connection, and is never resent. A clone's acknowledgement goes to every
 * connection of its owner, so a late one still says the clone finished and
 * where to add a tab if none appeared (`applyCloneAndAddCreated`). A routed
 * launch was delivered: its tab appears, or its instance reports its own
 * refusal. Failed and unconfirmed ones stay until dismissed.
 *
 * A duplicated browser tab restores the same list, while the page it was
 * copied from may still be carrying those launches out. It reports them the
 * same way, and never resends them either.
 */
export function restoreAddPaneRequests(stored: unknown): Record<string, AddPaneRequest> {
  if (!Array.isArray(stored)) return {};
  const restored: Record<string, AddPaneRequest> = {};
  for (const value of stored) {
    const request = storedAddPaneRequest(value);
    if (!request || request.status === "routed") continue;
    restored[request.requestId] = IN_FLIGHT_ADD_PANE_STATUSES.has(request.status)
      ? { ...request, status: "unconfirmed", error: unconfirmedAddPaneMessage(request, "connection") }
      : request;
  }
  return restored;
}

function loadAddPaneRequests(): Record<string, AddPaneRequest> {
  if (typeof sessionStorage === "undefined") return {};
  try {
    return restoreAddPaneRequests(JSON.parse(sessionStorage.getItem(ADD_PANE_REQUESTS_KEY) || "[]"));
  } catch {
    return {};
  }
}

function saveAddPaneRequests(requests: Record<string, AddPaneRequest>): void {
  if (typeof sessionStorage === "undefined") return;
  try {
    const kept = Object.values(requests).filter((request) => request.status !== "routed");
    if (kept.length) sessionStorage.setItem(ADD_PANE_REQUESTS_KEY, JSON.stringify(kept));
    else sessionStorage.removeItem(ADD_PANE_REQUESTS_KEY);
  } catch {
    // The launch list still works in memory if browser storage is unavailable.
  }
}

function machineHostname(state: AppState, sessionId: string, machineId: string | undefined): string | undefined {
  if (!machineId) return primaryInstance(selectSessionInstances(state, sessionId))?.hostname;
  return selectSessionInstances(state, sessionId).find((instance) => instance.machineId === machineId)?.hostname
    ?? state.machines.find((entry) => entry.machine.machineId === machineId)?.machine.hostname;
}

/** Why a new tab cannot be requested, or null. A tab on a named machine does
 *  not need the project running: the server starts that machine's instance. */
function newTabRefusal(
  state: AppState,
  sessionId: string,
  spec: AddPaneSpec,
  machineId: string | undefined,
): string | null {
  if (spec.mode !== "interactive") {
    return "Legacy bot creation is retired. Review an autonomous worker mandate instead.";
  }
  const kind = spec.kind ?? "agent";
  if (machineId) {
    if (!state.negotiatedCapabilities.has(PROJECT_INSTANCES_CAPABILITY)) {
      return "Choosing a machine for a new tab needs a newer APAS server.";
    }
    const instance = selectSessionInstances(state, sessionId)
      .find((candidate) => candidate.machineId === machineId);
    if (instance?.runtimeAccess === false) {
      // The server's own refusal for a tab on that instance.
      return noRuntimeAccessReason(instance.hostname);
    }
  } else if (!state.isAttached) {
    return "Project is not running. Start the CLI client first.";
  }
  const policy = state.projectPolicies[sessionId];
  const typedProvider = spec.provider as Provider;
  if (isRetiredPiProvider(spec.provider)) return PI_RETIRED_MESSAGE;
  if (isRetiredProviderModel(spec.provider, spec.model)) {
    return "MiniMax and GLM providers are no longer supported.";
  }
  if (!policy) {
    return "Waiting for an authoritative cluster policy; reload or update the project host CLI.";
  }
  if (policy.projectSuspended) {
    return "This project is suspended by a cluster administrator.";
  }
  if (spec.codexInstance) {
    if (typedProvider !== "codex" || kind !== "terminal") {
      return "Only a Codex terminal tab can run on a named Codex login.";
    }
    // An older server ignores the choice and would start the tab on the
    // machine owner's login.
    if (!state.negotiatedCapabilities.has(CODEX_INSTANCES_CAPABILITY)) {
      return "Choosing a Codex login needs a newer APAS server.";
    }
  }
  // `managed` and the policy's `teamAvailable` are leftovers of the removed
  // team mode: neither refuses nor permits anything.
  if (kind === "agent") {
    return "Conversation-only panes are retired. Create a Claude, Codex, or OpenCode terminal pane instead.";
  }
  if (!policyAllowsLaunch(policy, kind, typedProvider, spec.model)) {
    return `Launch profile ${launchProfileKey(kind, typedProvider, spec.model)} is disabled by cluster policy v${policy.version}.`;
  }
  return null;
}

/**
 * Send one `add_pane`. Against a server that negotiated instances it carries a
 * fresh request id, and the launch is tracked until the correlated answer; an
 * older server answers nothing, so its adds stay fire-and-forget as before.
 * `launchId` continues an existing launch (a clone and add) instead of
 * starting a new one.
 */
function sendAddPane(
  set: StoreSet,
  get: () => AppState,
  sessionId: string,
  spec: AddPaneSpec,
  machineId: string | undefined,
  launchId?: string,
): { success: boolean; error?: string; requestId?: string } {
  const state = get();
  const { ws } = state;
  if (!ws || ws.readyState !== WebSocket.OPEN) {
    return { success: false, error: "Not connected to server" };
  }
  const correlated = state.negotiatedCapabilities.has(PROJECT_INSTANCES_CAPABILITY);
  const addRequestId = correlated ? generateId() : undefined;
  const kind = spec.kind ?? "agent";
  try {
    ws.send(JSON.stringify({
      type: "add_pane",
      session_id: sessionId,
      provider: spec.provider,
      mode: spec.mode,
      label: spec.label || undefined,
      prompt: spec.prompt || undefined,
      model: spec.model || undefined,
      isolated_worktree: spec.isolatedWorktree === true ? true : undefined,
      role: spec.initialRole?.role || undefined,
      goal: spec.initialRole?.goal || undefined,
      backstory: spec.initialRole?.backstory || undefined,
      plan_review_mode: spec.initialRole?.planReviewMode || undefined,
      managed: kind === "terminal" ? false : (spec.managed ?? false),
      kind,
      machine_id: correlated ? machineId || undefined : undefined,
      request_id: addRequestId,
      codex_instance: spec.codexInstance || undefined,
    }));
  } catch {
    return { success: false, error: "The new tab could not be sent. Try again." };
  }
  if (!addRequestId) return { success: true };

  const requestId = launchId ?? addRequestId;
  const now = Date.now();
  set((current) => {
    const existing = current.addPaneRequests[requestId];
    return {
      addPaneRequests: {
        ...current.addPaneRequests,
        [requestId]: {
          ...(existing ?? {
            requestId,
            sessionId,
            provider: spec.provider,
            kind,
            label: spec.label || undefined,
            startedAt: now,
          }),
          machineId,
          hostname: machineHostname(current, sessionId, machineId) ?? existing?.hostname,
          status: "pending",
          addRequestId,
          error: undefined,
          updatedAt: now,
        },
      },
    };
  });
  addPaneGenerations.set(requestId, wsGeneration);
  scheduleAddPaneTimer(requestId, ADD_PANE_ANSWER_TIMEOUT_MS, () =>
    expireAddPaneRequest(set, get, requestId, "pending"));
  return { success: true, requestId };
}

/** Apply a correlated `add_pane_result`. Answers for launches that are no
 *  longer in flight (dismissed, or already unconfirmed) are ignored. */
function applyAddPaneResult(data: Record<string, unknown>, set: StoreSet, get: () => AppState) {
  const addRequestId = data.request_id;
  const sessionId = data.session_id;
  if (typeof addRequestId !== "string" || typeof sessionId !== "string") return;
  const request = Object.values(get().addPaneRequests).find((candidate) =>
    candidate.addRequestId === addRequestId && candidate.sessionId === sessionId);
  if (!request || (request.status !== "pending" && request.status !== "starting")) return;
  const machineId = typeof data.machine_id === "string" && data.machine_id
    ? data.machine_id
    : request.machineId;
  const paneId = typeof data.pane_id === "number" ? data.pane_id : request.paneId;
  const hostname = machineId === request.machineId
    ? request.hostname
    : machineHostname(get(), sessionId, machineId) ?? request.hostname;
  switch (data.status) {
    case "starting": {
      if (request.status !== "pending") return;
      patchAddPaneRequest(set, request.requestId, { status: "starting", machineId, hostname, paneId });
      scheduleAddPaneTimer(request.requestId, ADD_PANE_START_TIMEOUT_MS, () =>
        expireAddPaneRequest(set, get, request.requestId, "starting"));
      return;
    }
    case "routed": {
      clearAddPaneTimer(request.requestId);
      const listed = paneId != null
        && get().sessionId === sessionId
        && get().paneConfigs.some((pane) => pane.pane_id === paneId);
      if (listed || paneId == null) {
        // The tab is already in the roster, or there is nothing to wait for.
        set((state) => ({
          addPaneRequests: withoutAddPaneRequests(
            state.addPaneRequests,
            (candidate) => candidate.requestId === request.requestId,
          ),
        }));
        return;
      }
      patchAddPaneRequest(set, request.requestId, { status: "routed", machineId, hostname, paneId });
      scheduleAddPaneTimer(request.requestId, ADD_PANE_ROUTED_SETTLE_MS, () => {
        set((state) => ({
          addPaneRequests: withoutAddPaneRequests(
            state.addPaneRequests,
            (candidate) => candidate.requestId === request.requestId && candidate.status === "routed",
          ),
        }));
      });
      return;
    }
    case "failed": {
      patchAddPaneRequest(set, request.requestId, { machineId, hostname, paneId });
      const reason = typeof data.error === "string" && data.error.trim()
        ? data.error
        : "The server did not create the tab.";
      failAddPaneRequest(set, get, request.requestId, reason);
      return;
    }
    default:
      return;
  }
}

/**
 * Advance a clone and add when its clone is acknowledged. Returns whether the
 * acknowledgement belonged to one, so it is not also treated as a separate
 * project's creation.
 */
function applyCloneAndAddCreated(data: Record<string, unknown>, set: StoreSet, get: () => AppState): boolean {
  const cloneRequestId = data.request_id;
  if (typeof cloneRequestId !== "string") return false;
  const request = Object.values(get().addPaneRequests)
    .find((candidate) => candidate.cloneRequestId === cloneRequestId);
  if (!request) return false;
  if (request.machineId !== data.machine_id) return true;
  const host = addPaneHostLabel(request);
  const error = typeof data.error === "string" && data.error.trim() ? data.error : undefined;
  const projectId = typeof data.project_id === "string" ? data.project_id : undefined;
  const pending = pendingCloneAdds.get(request.requestId);
  if (request.status !== "cloning" || !pending) {
    // The launch was already reported unconfirmed; it never continues here. A
    // late success still tells the user where the checkout ended up. It must
    // not say that no tab was added: this page may be a duplicate of the
    // browser tab that sent the clone, which receives the same
    // acknowledgement and goes on to add the tab. Its tab then appears here
    // too, and the advice holds either way.
    if (request.status === "unconfirmed" && !error && projectId) {
      patchAddPaneRequest(set, request.requestId, {
        error: `The clone onto ${host} finished. If its tab does not appear in the tab bar, add one there from the new-tab menu.`,
      });
      get().listMachines();
    }
    return true;
  }
  clearAddPaneTimer(request.requestId);
  pendingCloneAdds.delete(request.requestId);
  if (error) {
    failAddPaneRequest(set, get, request.requestId, `Cloning onto ${host} failed: ${error}`);
    return true;
  }
  get().listMachines();
  if (projectId !== pending.joinProjectId) {
    failAddPaneRequest(
      set,
      get,
      request.requestId,
      `${host} registered the clone as a separate project instead of joining this one, so no tab was added.`,
    );
    return true;
  }
  const refusal = newTabRefusal(get(), request.sessionId, pending.spec, request.machineId);
  const sent = refusal
    ? { success: false, error: refusal }
    : sendAddPane(set, get, request.sessionId, pending.spec, request.machineId, request.requestId);
  if (!sent.success) {
    failAddPaneRequest(
      set,
      get,
      request.requestId,
      `Cloned onto ${host}, but the tab was not added: ${sent.error ?? "the request could not be sent"}`,
    );
  }
  return true;
}

const WS_URL = process.env.NEXT_PUBLIC_WS_URL || "wss://apas.mpaxos.com";
const DEEPSEEK_API_BASE_URL = "https://api.deepseek.com/anthropic";

export const useStore = create<AppState>((set, get) => ({
  // Auth state - initialize from localStorage if available
  token: typeof window !== 'undefined' ? localStorage.getItem("apas_token") : null,
  userId: typeof window !== 'undefined' ? localStorage.getItem("apas_user_id") : null,
  userEmail: typeof window !== 'undefined' ? localStorage.getItem("apas_user_email") : null,
  accountStatus: typeof window !== 'undefined'
    ? (localStorage.getItem("apas_account_status") as "active" | "suspended" | null)
    : null,
  serverVersion: null,
  negotiatedCapabilities: new Set(),
  isAuthenticated: false,

  connected: false,
  // Restore sessionId from localStorage to persist across page refreshes
  sessionId: typeof window !== 'undefined' ? localStorage.getItem("apas_session_id") : null,
  // Restore cliClientId from localStorage for per-project settings
  cliClientId: typeof window !== 'undefined' ? localStorage.getItem("apas_cli_client_id") : null,
  ws: null,
  refreshInterval: null,
  isAttached: false,
  reconnectAttempts: 0,
  reconnectTimeout: null,
  visibilityHandler: null,
  cliClients: [],
  cliLifecycleInventories: {},
  cliLifecycleOperations: {},
  cliLifecycleLatestBySession: {},
  sessions: [],
  sessionInstances: {},
  projectOpenStates: {},
  projectForgets: {},
  deletingProjects: {},
  departedProject: null,
  addPaneRequests: loadAddPaneRequests(),
  paneAutopilot: {},
  autopilotRequests: {},
  projectAutopilotPrompts: {},
  autopilotPromptRequests: {},
  codexInstances: {},
  codexInstanceRequests: {},
  messages: [],
  hasMoreMessages: false,
  isLoadingMore: false,
  isDualPane: false,
  paneConfigs: [],
  paneListReceived: false,
  paneMessages: {},
  paneHasMore: {},
  paneStatuses: {},
  workingPanesBySession: new Map(),
  paneModes: {},
  paneWorkSummaries: {},
  pausedPanes: [],
  paneDiffs: {},
  usageStats: {},
  projectFlags: {},
  projectPolicies: {},
  pendingInstances: {},
  teamRecordsBySession: new Map(),
  teamRecords: [],
  planReviewPending: [],
  answeredQuestions: loadAnsweredQuestions(),
  ompQuestions: loadOmpQuestionStates(),
  toasts: [],
  sessionCache: new Map(),
  unreadSessions: new Set(),
  sessionLastCreatedAt: new Map(),
  paneLastCreatedAt: new Map(),
  paneLoadingInitial: new Set(),
  reconnectWatermarks: new Map(),
  pendingSends: loadPendingSends(),
  pendingTerminalDeliveries: loadTerminalDeliveries(),
  pendingAnswers: loadPendingAnswers(),
  pendingLabels: loadPendingLabels(),
  loadingMorePane: null,
  // Legacy compat getters (populated from dynamic state)
  deadloopMessages: [],
  interactiveMessages: [],
  hasMoreDeadloop: false,
  hasMoreInteractive: false,
  isDeadloopPaused: false,
  interactiveStatus: null,
  deadloopStatus: null,
  usageLimits: new Map(),
  machines: [],
  machineListReceived: false,

  // The server still returns `cluster_role` for older clients, but it confers
  // nothing: an account administers the virtual cluster it hosts, and system
  // administration is a separate credential on a separate surface. It is
  // deliberately not stored.
  login: (token, userId, userEmail, accountStatus = "active") => {
    localStorage.setItem("apas_token", token);
    localStorage.setItem("apas_user_id", userId);
    localStorage.setItem("apas_user_email", userEmail);
    localStorage.setItem("apas_account_status", accountStatus);
    set((state) => ({
      token, userId, userEmail, accountStatus, isAuthenticated: true,
      ...(state.userId === userId ? {} : withoutCodexInstances(state)),
    }));
  },

  setUserEmail: (userEmail: string) => {
    localStorage.setItem("apas_user_email", userEmail);
    set({ userEmail });
  },

  setClusterIdentity: (userEmail, accountStatus) => {
    localStorage.setItem("apas_user_email", userEmail);
    localStorage.setItem("apas_account_status", accountStatus);
    set({ userEmail, accountStatus });
  },

  logout: () => {
    saveTerminalDeliveries([]);
    saveOmpQuestionStates(new Map());
    set({ pendingTerminalDeliveries: [], ompQuestions: new Map() });
    localStorage.removeItem("apas_token");
    localStorage.removeItem("apas_user_id");
    localStorage.removeItem("apas_user_email");
    // Cleared, not stored: older builds persisted a cluster role here and it
    // no longer means anything.
    localStorage.removeItem("apas_cluster_role");
    localStorage.removeItem("apas_account_status");
    localStorage.removeItem("apas_session_id");
    const { ws, reconnectTimeout, visibilityHandler } = get();

    // Clear reconnect timeout
    if (reconnectTimeout) {
      clearTimeout(reconnectTimeout);
    }

    // Remove visibility handler
    if (visibilityHandler && typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', visibilityHandler);
    }

    if (ws) {
      ws.close(1000, "User logged out");
    }
    set({
      token: null,
      userId: null,
      userEmail: null,
      accountStatus: null,
      isAuthenticated: false,
      connected: false,
      ws: null,
      sessionId: null,
      pendingSessionAttachment: null,
      pendingPaneSelection: null,
      teamRecordsBySession: new Map(),
      teamRecords: [],
      serverVersion: null,
      negotiatedCapabilities: new Set(),
      cliClients: [],
      cliLifecycleInventories: {},
      cliLifecycleOperations: {},
      cliLifecycleLatestBySession: {},
      sessions: [],
      sessionInstances: {},
      projectOpenStates: {},
      deletingProjects: {},
      departedProject: null,
      addPaneRequests: withoutAddPaneRequests(get().addPaneRequests, () => true),
      paneAutopilot: {},
      autopilotRequests: withoutAutopilotRequests(get().autopilotRequests, () => true),
      projectAutopilotPrompts: {},
      autopilotPromptRequests: withoutAutopilotPromptRequests(get().autopilotPromptRequests, () => true),
      ...withoutCodexInstances(get()),
      workingPanesBySession: new Map(),
      machines: [],
      machineListReceived: false,
      paneModes: {},
      paneWorkSummaries: {},
      projectPolicies: {},
      reconnectAttempts: 0,
      reconnectTimeout: null,
      visibilityHandler: null,
    });
  },

  connect: () => {
    const token = typeof window !== 'undefined' ? localStorage.getItem("apas_token") : null;
    if (!token) {
      storeDebugLog("No token found, cannot connect");
      return;
    }

    const { ws: currentWs, reconnectTimeout, visibilityHandler } = get();

    // Avoid opening duplicate sockets while one is already active/connecting.
    if (currentWs && (currentWs.readyState === WebSocket.OPEN || currentWs.readyState === WebSocket.CONNECTING)) {
      return;
    }

    // Clear any existing reconnect timeout
    if (reconnectTimeout) {
      clearTimeout(reconnectTimeout);
      set({ reconnectTimeout: null });
    }

    const ws = new WebSocket(`${WS_URL}/ws/web`);
    const generation = ++wsGeneration;

    // Liveness loop: a silently-stale WS (mobile OS throttling, NAT
    // timeout, server-side TCP RST swallowed) keeps readyState === OPEN
    // forever — ws.send() never throws and ws.onclose never fires. The
    // browser thinks it's connected; the server has moved on; messages
    // get dropped in both directions. Counter that by tracking inbound
    // liveness: every tick, send a Heartbeat (which the server echoes)
    // and check that we've seen *any* frame in the last `livenessMs`.
    // If not, close — onclose drives the existing reconnect path.
    let lastIncomingAt = Date.now();
    const heartbeatMs = 5_000;
    // Liveness window has to be comfortably larger than the worst-case
    // single-frame download — for big projects (1+ GB messages.jsonl
    // with multi-MB tool_result dumps) a single session_messages reply
    // can take 10-20s to arrive on cellular. The browser only fires
    // onmessage once the full frame lands, so `lastIncomingAt` doesn't
    // tick during the download. 30s gives headroom; truly-dead WSes
    // still surface within that window because heartbeat pings keep
    // round-tripping under normal conditions.
    const livenessMs = 30_000;
    const heartbeatHandle = setInterval(() => {
      if (ws.readyState !== WebSocket.OPEN) return;
      try {
        ws.send(JSON.stringify({ type: "heartbeat" }));
      } catch {
        // send throws only on rare states (CLOSING); onclose will fire shortly.
      }
      if (Date.now() - lastIncomingAt > livenessMs) {
        console.warn(
          `[ws] no inbound frame in ${Math.round((Date.now() - lastIncomingAt) / 1000)}s — closing to force reconnect`,
        );
        try {
          ws.close();
        } catch {
          // ignore — onclose handler still runs
        }
      }
    }, heartbeatMs);

    ws.onopen = () => {
      storeDebugLog("WebSocket connected, sending authentication...");
      // Reset reconnect attempts on successful connection
      set({ reconnectAttempts: 0 });
      lastIncomingAt = Date.now();
      // Send token for authentication
      ws.send(JSON.stringify({
        type: "authenticate",
        token,
        capabilities: [
          "project_policy_v1",
          "pane_work_summary_v1",
          "cli_lifecycle_v1",
          "autonomous_jobs_v1",
          "autonomous_workers_v1",
          PROJECT_INSTANCES_CAPABILITY,
          TAB_AUTOPILOT_CAPABILITY,
          PROJECT_AUTOPILOT_PROMPTS_CAPABILITY,
          PROJECT_OPEN_STATE_CAPABILITY,
          CODEX_INSTANCES_CAPABILITY,
        ],
        client_kind: "web",
        app_version: process.env.NEXT_PUBLIC_WEB_UI_VERSION || "development",
        protocol_version: 1,
      }));
    };

    ws.onmessage = (event) => {
      lastIncomingAt = Date.now();
      try {
        const data = JSON.parse(event.data);
        if (typeof data.type === "string" && data.type.startsWith("worker_")) {
          // Old-account and replaced sockets must never deliver protected worker hints.
          const state = get();
          if (generation === wsGeneration && state.ws === ws && state.token === token) {
            receiveWorkerMessage(data);
          }
          return;
        }
        // A socket this page has replaced, or closed at a sign-out, may
        // belong to another account.
        if (typeof data.type === "string" && data.type.startsWith("codex_instance")
          && (generation !== wsGeneration || get().ws !== ws)) {
          return;
        }
        handleServerMessage(data, set, get);
      } catch (e) {
        // A JSON error quotes the text it stopped at, which can be a name, an
        // email or a one-time code.
        console.error("Failed to parse message:", e instanceof SyntaxError ? "not valid JSON" : e);
      }
    };

    ws.onclose = (event) => {
      storeDebugLog("WebSocket disconnected", event.code, event.reason);
      clearInterval(heartbeatHandle);
      set({ connected: false, ws: null, cliClients: [], isAttached: false });
      set((state) => {
        const ompQuestions = new Map(state.ompQuestions);
        for (const [key, question] of ompQuestions) {
          if (question.phase === "submitting") ompQuestions.set(key, {
            ...question, phase: "uncertain", error: "Connection lost. Check the terminal; this submission will not be replayed.",
          });
        }
        saveOmpQuestionStates(ompQuestions);
        return { ompQuestions };
      });
      set((state) => ({
        pendingInstances: Object.fromEntries(Object.entries(state.pendingInstances).map(([id, operation]) => [
          id,
          operation.source === "local" && operation.status === "pending"
            ? { ...operation, status: "unconfirmed" as const, error: "Connection lost before confirmation. Your folder is retained. Reconnect and retry manually to confirm registration." }
            : operation,
        ])),
        // Pushed instance sets stop arriving with the socket; the next
        // attach replays them.
        sessionInstances: {},
        // So do open-state frames. The session and machine lists keep the
        // recorded state they last carried.
        projectOpenStates: {},
        // So do autopilot states. Until they are replayed every tab reads as
        // not reported, which is what is known.
        paneAutopilot: {},
        // And each project's saved prompts, replayed on attach.
        projectAutopilotPrompts: {},
      }));
      // An autopilot receipt goes only to the connection that asked. A request
      // still waiting for one is reported as not confirmed; it is never
      // resent, because a pause or stop stays in force on the tab's machine
      // and a start or resume may already have been taken.
      markAutopilotRequestsUnconfirmed(set, "connection", (request) =>
        request.status === "pending"
          && (autopilotRequestGenerations.get(request.requestId) ?? 0) <= generation);
      // A change to saved prompts may already be in the project's .apas.
      markAutopilotPromptRequestsUnconfirmed(set, "connection", (request) =>
        request.status === "pending"
          && (autopilotPromptRequestGenerations.get(request.requestId) ?? 0) <= generation);
      // The machine may already have made a change to its Codex instances.
      markCodexInstanceRequestsUnconfirmed(set, "connection", (request) =>
        (codexInstanceRequestGenerations.get(request.requestId) ?? 0) <= generation);
      // New-tab answers go only to the connection that asked, so any still
      // outstanding on this socket are lost. Report them; never resend.
      markAddPaneRequestsUnconfirmed(set, get, (_request, sentOn) =>
        sentOn === undefined || sentOn <= generation);

      // Auto-reconnect with exponential backoff (unless intentionally disconnected)
      if (event.code !== 1000) {
        const { reconnectAttempts } = get();
        const maxAttempts = 10;
        if (reconnectAttempts < maxAttempts) {
          const delay = Math.min(1000 * Math.pow(2, reconnectAttempts), 30000);
          storeDebugLog(`Scheduling reconnect attempt ${reconnectAttempts + 1} in ${delay}ms`);
          const timeout = setTimeout(() => {
            storeDebugLog(`Reconnect attempt ${reconnectAttempts + 1}`);
            set({ reconnectAttempts: reconnectAttempts + 1 });
            get().connect();
          }, delay);
          set({ reconnectTimeout: timeout });
        } else {
          storeDebugLog("Max reconnect attempts reached");
        }
      }
    };

    ws.onerror = (error) => {
      console.error("WebSocket error:", error);
    };

    // Add visibility change listener for mobile (only once)
    if (!visibilityHandler && typeof document !== 'undefined') {
      const handler = () => {
        if (document.visibilityState === 'visible') {
          const { ws, connected, sessionId, isAttached } = get();
          storeDebugLog("App became visible, checking connection...", { connected, isAttached, sessionId });
          if (!connected || !ws || ws.readyState !== WebSocket.OPEN) {
            storeDebugLog("Connection lost while in background, reconnecting...");
            set({ reconnectAttempts: 0 });
            get().connect();
          } else {
            // WS *looks* alive — but a silently-stale WS (mobile OS
            // throttling, power saving, sleep/wake cycles) can swallow
            // stream_messages without ever triggering onclose. Trusting
            // readyState alone left users staring at stale tabs after
            // unhiding. Refresh ancillary state AND fire a tail catchup
            // for the current session so any messages we missed while
            // backgrounded land before the user starts reading.
            storeDebugLog("Connection appears healthy, refreshing data...");
            get().refreshCliClients();
            get().listSessions();
            if (sessionId) {
              requestCatchupIfNeeded(get, sessionId);
            }
            // If sessionId is set but isAttached is false (server-side
            // attachment got dropped for some reason), reattach without
            // forceReload — cache-first so the user keeps their messages.
            if (sessionId && !isAttached) {
              storeDebugLog("Session was detached server-side; soft re-attach...");
              get().attachSession(sessionId, false);
            }
          }
        }
      };
      document.addEventListener('visibilitychange', handler);
      set({ visibilityHandler: handler });
    }

    set({ ws });
  },

  disconnect: () => {
    const { ws, reconnectTimeout, visibilityHandler } = get();
    get().stopAutoRefresh();

    if (reconnectTimeout) {
      clearTimeout(reconnectTimeout);
    }

    if (visibilityHandler && typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', visibilityHandler);
    }

    if (ws) {
      ws.close(1000, "User disconnected");
    }
    set({
      connected: false,
      ws: null,
      sessionId: null,
      pendingSessionAttachment: null,
      pendingPaneSelection: null,
      teamRecords: [],
      serverVersion: null,
      cliClients: [],
      cliLifecycleInventories: {},
      cliLifecycleOperations: {},
      cliLifecycleLatestBySession: {},
      sessionInstances: {},
      projectOpenStates: {},
      addPaneRequests: withoutAddPaneRequests(get().addPaneRequests, () => true),
      ...withoutCodexInstances(get()),
      machines: [],
      machineListReceived: false,
      paneModes: {},
      isAttached: false,
      reconnectAttempts: 0,
      reconnectTimeout: null,
      visibilityHandler: null,
    });
  },

  startSession: (cliClientId?: string) => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      console.error("WebSocket not connected");
      return;
    }

    set({
      messages: [],
      sessionId: null,
      pendingSessionAttachment: null,
      pendingPaneSelection: null,
      teamRecords: [],
      paneMessages: {},
      paneHasMore: {},
      paneStatuses: {},
      paneModes: {},
      pausedPanes: [],
      paneConfigs: [],
      paneListReceived: false,
      answeredQuestions: new Map(),
      deadloopMessages: [],
      interactiveMessages: [],
      isDualPane: false,
      isDeadloopPaused: false,
      interactiveStatus: null,
      deadloopStatus: null,
    });

    ws.send(JSON.stringify({
      type: "start_session",
      cli_client_id: cliClientId || null
    }));
  },

  pendingPaneSelection: null,
  pendingSessionAttachment: null,

  openSessionPane: (sessionId: string, paneId: number) => {
    set({ pendingPaneSelection: { sessionId, paneId } });
    get().attachSession(sessionId);
  },

  clearPendingPaneSelection: () => set({ pendingPaneSelection: null }),

  attachSession: (sessionId: string, forceReload = false) => {
    const state = get();
    const { ws, sessionId: currentSessionId } = state;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      console.error("WebSocket not connected");
      return;
    }

    set({
      pendingSessionAttachment: {
        sessionId,
        forceReload,
        requestedFromSessionId: currentSessionId,
      },
      // A frame held for a project this viewer is leaving may not be kept
      // up to date while it is away. The attach replays the frame of the
      // project it goes to; until then the polled lists say the state.
      ...(sessionId !== currentSessionId && Object.keys(state.projectOpenStates).length > 0
        ? { projectOpenStates: {} }
        : {}),
    });
    ws.send(JSON.stringify({
      type: "attach_session",
      session_id: sessionId,
    }));
  },

  commitSessionAttachment: (sessionId: string, hasActiveClient: boolean, forceReload = false) => {
    const state = get();
    const { sessionId: currentSessionId } = state;

    localStorage.setItem("apas_session_id", sessionId);

    const isSameSession = currentSessionId === sessionId;

    const { cliClients, sessions } = state;

    const sessionInfo = sessions.find(s => s.id === sessionId);
    // Prefer live active-session mapping over persisted session metadata,
    // and among several live instances the primary's (see
    // liveSessionCliClientId).
    const newCliClientId = liveSessionCliClientId(
      cliClients,
      sessionId,
      sessionInfo?.cliClientId,
      state.cliClientId,
    ) ?? sessionInfo?.cliClientId ?? null;

    if (newCliClientId) {
      localStorage.setItem("apas_cli_client_id", newCliClientId);
    }

    if (!isSameSession || forceReload) {
      // Snapshot the session we're leaving so we can restore it instantly
      // next time the user comes back. Only snapshot if the session had
      // any messages — otherwise we'd cache an empty state and shadow a
      // fresh fetch on return.
      const sessionCache = new Map(state.sessionCache);
      if (
        currentSessionId &&
        currentSessionId !== sessionId &&
        (state.messages.length > 0 || Object.keys(state.paneMessages).length > 0)
      ) {
        const entry: SessionCacheEntry = {
          messages: state.messages,
          paneMessages: state.paneMessages,
          paneHasMore: state.paneHasMore,
          paneConfigs: state.paneConfigs,
          paneListReceived: state.paneListReceived,
          paneModes: state.paneModes,
          hasMoreMessages: state.hasMoreMessages,
          isDualPane: state.isDualPane,
          answeredQuestions: state.answeredQuestions,
          cachedAt: Date.now(),
          // Carry the catchup watermark into the snapshot so a future
          // page load can ask the server for messages newer than this
          // instead of falsely trusting the stale cache forever.
          lastCreatedAt: state.sessionLastCreatedAt.get(currentSessionId),
          paneLastCreatedAt: paneWatermarksToRecord(
            state.paneLastCreatedAt.get(currentSessionId),
          ),
        };
        sessionCache.set(currentSessionId, entry);
        // Mirror the snapshot to IndexedDB so it survives a reload —
        // fire and forget; failure just means next reload re-fetches.
        saveSnapshotIdb(currentSessionId, entry);
        // Cap the cache to prevent unbounded growth across long sessions
        // of project hopping. LRU by insertion order — Map preserves it.
        const MAX_CACHED_SESSIONS = 12;
        while (sessionCache.size > MAX_CACHED_SESSIONS) {
          const oldest = sessionCache.keys().next().value;
          if (oldest === undefined) break;
          sessionCache.delete(oldest);
          deleteSnapshotIdb(oldest);
        }
      }

      // Restore from cache if we have a snapshot — instant tab switch.
      // Server-side session_messages will still arrive and replace as the
      // authoritative state.
      const cached = forceReload ? undefined : sessionCache.get(sessionId);
      // Drop the unread indicator for the session we're navigating into.
      const unreadSessions = state.unreadSessions.has(sessionId)
        ? (() => {
            const next = new Set(state.unreadSessions);
            next.delete(sessionId);
            return next;
          })()
        : state.unreadSessions;
      if (cached) {
        set({
          sessionId,
          departedProject: null,
          cliClientId: newCliClientId,
          teamRecords: state.teamRecordsBySession.get(sessionId) ?? [],
          messages: cached.messages,
          paneMessages: cached.paneMessages,
          paneHasMore: cached.paneHasMore,
          paneConfigs: cached.paneConfigs,
          paneListReceived: cached.paneListReceived === true,
          paneModes: cached.paneModes,
          hasMoreMessages: cached.hasMoreMessages,
          isDualPane: cached.isDualPane,
          answeredQuestions: cached.answeredQuestions,
          // Live state that doesn't survive a switch — refresh on attach.
          paneStatuses: {},
          pausedPanes: [],
          deadloopMessages: cached.paneMessages[paneKey(PANE_ID_DEADLOOP)] ?? [],
          interactiveMessages: cached.paneMessages[paneKey(PANE_ID_INTERACTIVE)] ?? [],
          isAttached: hasActiveClient,
          isDeadloopPaused: false,
          interactiveStatus: null,
          deadloopStatus: null,
          paneLoadingInitial: new Set(),
          paneWorkSummaries: {},
          sessionCache,
          unreadSessions,
        });
      } else {
        set({
          sessionId,
          departedProject: null,
          cliClientId: newCliClientId,
          teamRecords: state.teamRecordsBySession.get(sessionId) ?? [],
          messages: [],
          paneMessages: {},
          paneHasMore: {},
          paneStatuses: {},
          paneModes: {},
          pausedPanes: [],
          paneConfigs: [],
          paneListReceived: false,
          answeredQuestions: new Map(),
          deadloopMessages: [],
          interactiveMessages: [],
          isDualPane: false,
          isAttached: hasActiveClient,
          isDeadloopPaused: false,
          interactiveStatus: null,
          deadloopStatus: null,
          paneWorkSummaries: {},
          sessionCache,
          unreadSessions,
        });
      }
    } else {
      set((state) => ({
        isAttached: hasActiveClient,
        cliClientId: newCliClientId,
        teamRecords: state.teamRecordsBySession.get(sessionId) ?? [],
        // Re-attaching is a fresh live-status snapshot even when the user is
        // reopening the session they just left. The server replays every
        // active status but represents idle panes by absence, so retaining a
        // previous positive value here can leave a false Working pill forever.
        paneStatuses: {},
        interactiveStatus: null,
        deadloopStatus: null,
      }));
    }

    // If we restored from cache, the live attach reply gets dedupe-skipped
    // ("live state wins") and the gap that landed while this tab was a
    // background session stays empty. Catchup fills it lazily — at most
    // one per-tab attach, naturally rate-limited by user clicks rather
    // than fired in parallel across every cached session on reconnect.
    if (!isSameSession && !forceReload && state.sessionCache.has(sessionId)) {
      requestCatchupIfNeeded(get, sessionId);
    }
  },

  setProjectDeleting: (projectId: string, deleting: boolean) => {
    set((state) => {
      if (deleting === (state.deletingProjects[projectId] === true)) return {};
      const deletingProjects = { ...state.deletingProjects };
      if (deleting) deletingProjects[projectId] = true;
      else delete deletingProjects[projectId];
      return { deletingProjects };
    });
  },

  forgetProject: (projectId: string, options?: { deleted?: boolean }) => {
    set((state) => {
      const removedSessions = state.sessions
        .filter((session) => (session.projectId ?? session.id) === projectId);
      const removedSessionIds = new Set(removedSessions.map((session) => session.id));
      const deleted = options?.deleted === true || state.deletingProjects[projectId] === true;
      const deletingProjects = Object.fromEntries(
        Object.entries(state.deletingProjects).filter(([id]) => id !== projectId),
      ) as Record<string, true>;
      const sessionCache = new Map(state.sessionCache);
      const teamRecordsBySession = new Map(state.teamRecordsBySession);
      const paneWorkSummaries = Object.fromEntries(
        Object.entries(state.paneWorkSummaries).filter(
          ([key]) => ![...removedSessionIds].some((id) => key.startsWith(`${id}/`)),
        ),
      );
      const cliLifecycleInventories = Object.fromEntries(
        Object.entries(state.cliLifecycleInventories).filter(
          ([sessionId]) => !removedSessionIds.has(sessionId),
        ),
      );
      const cliLifecycleOperations = Object.fromEntries(
        Object.entries(state.cliLifecycleOperations).filter(
          ([, status]) => !removedSessionIds.has(status.sessionId),
        ),
      );
      const cliLifecycleLatestBySession = Object.fromEntries(
        Object.entries(state.cliLifecycleLatestBySession).filter(
          ([sessionId]) => !removedSessionIds.has(sessionId),
        ),
      );
      const ompQuestions = new Map([...state.ompQuestions].filter(([, question]) => !removedSessionIds.has(question.sessionId)));
      saveOmpQuestionStates(ompQuestions);
      const sessionInstances = Object.fromEntries(
        Object.entries(state.sessionInstances).filter(
          ([sessionId]) => !removedSessionIds.has(sessionId),
        ),
      );
      const addPaneRequests = withoutAddPaneRequests(
        state.addPaneRequests,
        (request) => removedSessionIds.has(request.sessionId),
      );
      const projectOpenStates = Object.fromEntries(
        Object.entries(state.projectOpenStates).filter(([id]) => id !== projectId),
      );
      const autopilot = withoutAutopilotOfSessions(state, removedSessionIds);
      for (const id of removedSessionIds) {
        sessionCache.delete(id);
        teamRecordsBySession.delete(id);
        void deleteSnapshotIdb(id);
      }
      const activeRemoved = Boolean(
        state.sessionId && removedSessionIds.has(state.sessionId),
      );
      const pendingRemoved = Boolean(
        state.pendingSessionAttachment &&
        removedSessionIds.has(state.pendingSessionAttachment.sessionId),
      );
      if (activeRemoved && typeof window !== "undefined") {
        localStorage.removeItem("apas_session_id");
        localStorage.removeItem("apas_cli_client_id");
      }
      return {
        sessions: state.sessions.filter(
          (session) => (session.projectId ?? session.id) !== projectId,
        ),
        sessionCache,
        ompQuestions,
        teamRecordsBySession,
        paneWorkSummaries,
        cliLifecycleInventories,
        cliLifecycleOperations,
        cliLifecycleLatestBySession,
        sessionInstances,
        projectOpenStates,
        deletingProjects,
        projectForgets: {
          ...state.projectForgets,
          [projectId]: (state.projectForgets[projectId] ?? 0) + 1,
        },
        addPaneRequests,
        ...autopilot,
        ...(pendingRemoved
          ? {
              pendingSessionAttachment: null,
              pendingPaneSelection: null,
            }
          : {}),
        ...(activeRemoved
          ? {
              // The workspace says which project is gone, when it was
              // deleted; leaving for another reason says nothing of it.
              departedProject: deleted
                ? {
                    projectId,
                    name: removedSessions.find((session) => session.id === state.sessionId)
                      ?.workingDir?.split("/").filter(Boolean).pop(),
                  }
                : null,
              sessionId: null,
              cliClientId: null,
              isAttached: false,
              messages: [],
              paneMessages: {},
              paneHasMore: {},
              paneStatuses: {},
              paneModes: {},
              pausedPanes: [],
              paneConfigs: [],
              paneListReceived: false,
              teamRecords: [],
              deadloopMessages: [],
              interactiveMessages: [],
              isDualPane: false,
              isDeadloopPaused: false,
              interactiveStatus: null,
              deadloopStatus: null,
            }
          : {}),
      };
    });
  },

  refreshCliClients: () => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return;
    }
    ws.send(JSON.stringify({ type: "list_cli_clients" }));
  },

  listMachines: () => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return;
    }
    ws.send(JSON.stringify({ type: "list_machines" }));
  },

  openProject: (machineId: string, projectId: string) => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    ws.send(JSON.stringify({
      type: "start_machine_project_cli",
      machine_id: machineId,
      project_id: projectId,
      // Always the whole project. The web never names one machine alone.
      all_instances: true,
    }));
    return true;
  },

  closeProject: (machineId: string, projectId: string) => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    ws.send(JSON.stringify({
      type: "stop_machine_project_cli",
      machine_id: machineId,
      project_id: projectId,
      all_instances: true,
    }));
    return true;
  },

  forgetMachinePanes: (sessionId: string, machineId: string) => {
    const { ws, showToast } = get();
    if (!sessionId || !machineId) return false;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      showToast("Not connected — try again in a moment", "error");
      return false;
    }
    try {
      ws.send(JSON.stringify({
        type: "forget_machine_panes",
        session_id: sessionId,
        machine_id: machineId,
      }));
    } catch {
      showToast("The request could not be sent. Try again.", "error");
      return false;
    }
    return true;
  },

  createProjectInstance: (
    machineId: string,
    gitRemote: string,
    instanceName: string,
    branch: string,
    cloneUrl?: string,
    basePath?: string,
    clusterOwnerUserId?: string,
  ): boolean => {
    const { ws, showToast } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      showToast("Not connected — try again in a moment", "error");
      return false;
    }
    const requestId =
      typeof crypto !== "undefined" && crypto.randomUUID
        ? crypto.randomUUID()
        : `req-${Date.now()}`;
    ws.send(JSON.stringify({
      type: "create_project_instance",
      machine_id: machineId,
      git_remote: gitRemote,
      instance_name: instanceName,
      branch,
      clone_url: cloneUrl || undefined,
      base_path: basePath || undefined,
      cluster_owner_user_id: clusterOwnerUserId || undefined,
      request_id: requestId,
    }));
    // Feedback now, not when the daemon finishes. It clones the repo before
    // acking — tens of seconds on a large one — and until this existed the
    // click did nothing visible for that whole time.
    set((state) => ({
      pendingInstances: {
        ...state.pendingInstances,
        [requestId]: {
          source: "clone",
          status: "pending",
          requestId,
          machineId,
          instanceName,
          gitRemote,
          startedAt: Date.now(),
        },
      },
    }));
    showToast(`Creating ${instanceName} — cloning, this can take a minute`, "info");
    return true;
  },

  registerLocalProject: (machineId, path, clusterOwnerUserId) => {
    const requestId = crypto.randomUUID();
    const operation: CreationOperation = {
      source: "local", status: "pending", requestId, machineId, path,
      clusterOwnerUserId, startedAt: Date.now(),
    };
    set((state) => ({ pendingInstances: { ...state.pendingInstances, [requestId]: operation } }));
    try {
      const { ws } = get();
      if (!ws || ws.readyState !== WebSocket.OPEN) throw new Error("Not connected. Reconnect and try again.");
      ws.send(JSON.stringify({
        type: "register_local_project",
        machine_id: machineId,
        cluster_owner_user_id: clusterOwnerUserId,
        path,
        request_id: requestId,
      }));
    } catch (cause) {
      set((state) => ({
        pendingInstances: {
          ...state.pendingInstances,
          [requestId]: { ...operation, status: "failed", error: cause instanceof Error ? cause.message : "Could not send registration. Try again." },
        },
      }));
    }
    return requestId;
  },

  dismissCreationOperation: (requestId) => {
    set((state) => {
      if (state.pendingInstances[requestId]?.status === "pending") return state;
      const next = { ...state.pendingInstances };
      delete next[requestId];
      return { pendingInstances: next };
    });
  },

  setMachineDeepseekConfig: (
    machineId: string,
    apiKey?: string,
    clearApiKey: boolean = false,
  ) => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return false;
    }
    const normalizedApiKey =
      apiKey && apiKey.trim().length > 0 ? apiKey.trim() : undefined;

    set((state) => ({
      machines: state.machines.map((entry) => {
        if (entry.machine.machineId !== machineId) return entry;
        const existingBackend = entry.machine.deepseekBackend;
        return {
          ...entry,
          machine: {
            ...entry.machine,
            deepseekBackend: {
              apiBaseUrl: DEEPSEEK_API_BASE_URL,
              apiKeyConfigured: clearApiKey
                ? false
                : normalizedApiKey
                ? true
                : existingBackend?.apiKeyConfigured ?? false,
            },
          },
        };
      }),
    }));

    ws.send(JSON.stringify({
      type: "set_machine_deepseek_config",
      machine_id: machineId,
      api_base_url: DEEPSEEK_API_BASE_URL,
      api_key: normalizedApiKey,
      clear_api_key: clearApiKey,
    }));
    return true;
  },

  listSessions: () => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return;
    }
    ws.send(JSON.stringify({ type: "list_sessions" }));
  },

  loadSessionMessages: (sessionId: string) => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return;
    }
    localStorage.setItem("apas_session_id", sessionId);
    set({
      sessionId,
      departedProject: null,
      messages: [],
      paneMessages: {},
      paneHasMore: {},
      paneStatuses: {},
      paneModes: {},
      pausedPanes: [],
      paneConfigs: [],
      paneListReceived: false,
      answeredQuestions: new Map(),
      deadloopMessages: [],
      interactiveMessages: [],
      isDeadloopPaused: false,
      interactiveStatus: null,
      deadloopStatus: null,
      isDualPane: false,
      isAttached: false
    });
    // Cap the initial all-panes load. The server returns up to `limit`
    // messages PER pane; with 6-8 managed panes the default of 100 means
    // 600-800 messages arrive in one frame and get parsed + markdown-
    // rendered synchronously on attach, freezing the tab on open. 30/pane
    // is plenty for the newest-message view; older history pages in on
    // scroll via loadMoreMessages.
    ws.send(JSON.stringify({ type: "get_session_messages", session_id: sessionId, limit: 30 }));
  },

  loadSessionActivity: (sessionId: string) => {
    const { ws } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    ws.send(JSON.stringify({
      type: "get_session_messages",
      session_id: sessionId,
      limit: 30,
    }));
  },

  sendMessage: (text: string) => {
    const { ws, sessionId } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      console.error("WebSocket not connected");
      return;
    }

    const userMessage: Message = {
      id: generateId(),
      role: "user",
      content: text,
      timestamp: new Date(),
      outputType: { type: "text" },
    };
    set((state) => ({ messages: [...state.messages, userMessage] }));

    if (!sessionId) {
      ws.send(JSON.stringify({ type: "start_session" }));
    }

    // `session_id` is required for multi-attached connections: the server
    // routes pane-scoped messages on it instead of the connection's
    // last-attached session, which is non-deterministic. See store.ts:1623
    // (cached-session subscribe loop) and ws_web.rs:1328 (overwrites the
    // connection's tracked session on every attach).
    ws.send(JSON.stringify({ type: "input", session_id: sessionId, text }));
  },

  addMessage: (message: Message) => {
    set((state) => ({ messages: [...state.messages, message] }));
  },

  approve: (toolCallId: string) => {
    const { ws, sessionId } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "approve", session_id: sessionId, tool_call_id: toolCallId }));
    }
  },

  reject: (toolCallId: string) => {
    const { ws, sessionId } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "reject", session_id: sessionId, tool_call_id: toolCallId }));
    }
  },

  answerQuestion: (toolUseId: string, answers: Record<string, string>) => {
    if (toolUseId.startsWith("omp:")) return;
    const { ws, sessionId, showToast } = get();
    const canSend = ws && ws.readyState === WebSocket.OPEN;
    if (canSend) {
      ws.send(
        JSON.stringify({
          type: "answer_question",
          // Route to the session this question belongs to (the one the
          // user is viewing). Without it the server falls back to the
          // connection's last-attached session, which the multi-session
          // fan-out drifts — sending the answer to the wrong project.
          session_id: sessionId,
          tool_use_id: toolUseId,
          answers,
        }),
      );
      showToast("Answer sent to Claude", "success");
    } else {
      showToast("Not connected — answer queued for retry", "info");
    }
    // Enqueue into the pending-answer queue AND persist immediately.
    // Reasons this needs to live in localStorage, not just in-memory:
    // (1) A page refresh right after submit was previously losing the
    //     submitted state — the card would ask again.
    // (2) A ws.send() on a "silently stale" socket (readyState OPEN but
    //     TCP dead) drops the frame. The pending-answer queue is
    //     flushed on every reconnect so the answer eventually lands.
    // Confirmed root cause on mako Claude-6: server messages.jsonl AND
    // claude's on-disk session jsonl both show a 16-min gap between
    // the AskUserQuestion tool_use and its cancel tool_result — the
    // answer never reached claude's stdin.
    set((state) => {
      const alreadyAnswered = new Map(state.answeredQuestions);
      alreadyAnswered.set(toolUseId, answers);
      saveAnsweredQuestions(alreadyAnswered);
      const filtered = state.pendingAnswers.filter((p) => p.toolUseId !== toolUseId);
      const next: PendingAnswer[] = [
        ...filtered,
        {
          toolUseId,
          answers,
          sessionId: sessionId ?? "",
          createdAt: Date.now(),
          attempts: canSend ? 1 : 0,
        },
      ];
      savePendingAnswers(next);
      return { answeredQuestions: alreadyAnswered, pendingAnswers: next };
    });
  },

  answerOmpQuestion: (request) => {
    const { sessionId, paneId, toolUseId, dialogId, answers, cancel = false } = request;
    const key = ompQuestionKey(sessionId, paneId, toolUseId);
    const current = get().ompQuestions.get(key);
    if (!sessionId || !Number.isInteger(paneId) || !dialogId || !current ||
        current.dialogId !== dialogId || current.phase !== "pending") return;
    const requestId = generateId();
    const ws = get().ws;
    const canSend = ws?.readyState === WebSocket.OPEN;
    const update: OmpQuestionState = {
      ...current, requestId, phase: canSend ? "submitting" : "uncertain",
      error: canSend ? undefined : "Not connected. Answer in the terminal; this submission will not be replayed.",
    };
    set((state) => {
      const ompQuestions = new Map(state.ompQuestions);
      ompQuestions.set(key, update);
      saveOmpQuestionStates(ompQuestions);
      return { ompQuestions };
    });
    if (!canSend || !ws) return;
    try {
      ws.send(JSON.stringify({
        type: "answer_omp_question", session_id: sessionId, pane_id: paneId,
        tool_use_id: toolUseId, dialog_id: dialogId, request_id: requestId,
        answers: cancel ? [] : answers, cancel,
      } satisfies AnswerOmpQuestionMessage));
    } catch {
      set((state) => {
        const ompQuestions = new Map(state.ompQuestions);
        const latest = ompQuestions.get(key);
        if (!latest || latest.requestId !== requestId || latest.result) return {};
        ompQuestions.set(key, { ...latest, phase: "uncertain", error: "Delivery is uncertain. Answer in the terminal." });
        saveOmpQuestionStates(ompQuestions);
        return { ompQuestions };
      });
    }
    setTimeout(() => {
      set((state) => {
        const latest = state.ompQuestions.get(key);
        if (!latest || latest.requestId !== requestId || latest.phase !== "submitting") return {};
        const ompQuestions = new Map(state.ompQuestions);
        ompQuestions.set(key, { ...latest, phase: "uncertain", error: "No acknowledgement received. Check the terminal; this submission will not be replayed." });
        saveOmpQuestionStates(ompQuestions);
        return { ompQuestions };
      });
    }, 15_000);
  },

  showToast: (message: string, kind: ToastKind = "info") => {
    const id = generateId();
    set((state) => ({ toasts: [...state.toasts, { id, kind, message }] }));
  },

  dismissToast: (id: string) => {
    set((state) => ({ toasts: state.toasts.filter((t) => t.id !== id) }));
  },

  clearMessages: () => {
    set({ messages: [] });
  },

  loadPaneMessagesIfNeeded: (paneId: number) => {
    const { ws, sessionId, paneMessages, paneLoadingInitial } = get();
    if (!sessionId) return;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    // `undefined` = never fetched. An empty array `[]` means the
    // pane was fetched and is genuinely empty — don't refetch.
    if (paneMessages[paneKey(paneId)] !== undefined) return;
    if (paneLoadingInitial.has(paneId)) return;
    // Reserve the in-flight slot AND seed the bucket as []. The seed
    // satisfies the "trust local" rule's `existing.length === 0`
    // accept-snapshot branch (so the reply still populates), and the
    // `!== undefined` check above blocks redundant re-fetches by
    // re-renders.
    set((state) => {
      const nextLoading = new Set(state.paneLoadingInitial);
      nextLoading.add(paneId);
      return {
        paneLoadingInitial: nextLoading,
        paneMessages: { ...state.paneMessages, [paneKey(paneId)]: [] },
      };
    });
    ws.send(
      JSON.stringify({
        type: "get_session_messages",
        session_id: sessionId,
        pane_id: paneId,
        limit: 30,
      }),
    );
    // Fallback: a pane that returns no messages won't appear in
    // paneMsgBuckets so the session_messages handler can't clear
    // its in-flight marker. Clear after 30s either way so a future
    // refresh attempt isn't blocked.
    const requestedSessionId = sessionId;
    setTimeout(() => {
      const cur = get();
      if (cur.sessionId !== requestedSessionId) return;
      if (!cur.paneLoadingInitial.has(paneId)) return;
      set((state) => {
        const next = new Set(state.paneLoadingInitial);
        next.delete(paneId);
        return { paneLoadingInitial: next };
      });
    }, 30_000);
  },

  refreshPaneWindow: (paneId: number, limit = 50) => {
    // Re-fetch the newest contiguous slice for a pane; the session_messages
    // handler reconciles it as a sliding window (see the isDualPane branch),
    // keeping older cached history and OVERWRITING the recent range. Unlike
    // loadPaneMessagesIfNeeded this fires even when the bucket is already
    // populated — it's how a reconnect/reload heals a hole left below the
    // watermark, which the after_created_at catchup can never backfill.
    const { ws, sessionId } = get();
    if (!sessionId) return;
    if (!ws || ws.readyState !== WebSocket.OPEN) return;
    ws.send(
      JSON.stringify({
        type: "get_session_messages",
        session_id: sessionId,
        pane_id: paneId,
        limit,
      }),
    );
  },

  listPaneWorkSummaries: (summarySessionId, paneId, includeCurrent = true) => {
    const { ws, negotiatedCapabilities, paneWorkSummaries } = get();
    if (!negotiatedCapabilities.has("pane_work_summary_v1")) return false;
    if (!ws || ws.readyState !== WebSocket.OPEN) return false;
    const key = paneWorkSummaryKey(summarySessionId, paneId);
    const existing = paneWorkSummaries[key];
    if (existing?.loading) return false;
    if (existing?.requestedAt && Date.now() - existing.requestedAt < 1_000) return false;
    set((state) => ({
      paneWorkSummaries: {
        ...state.paneWorkSummaries,
        [key]: {
          summaries: existing?.summaries ?? [],
          availability: existing?.availability ?? "unknown",
          loading: true,
          requestedAt: Date.now(),
        },
      },
    }));
    ws.send(JSON.stringify({
      type: "list_pane_work_summaries",
      session_id: summarySessionId,
      pane_id: paneId,
      include_current: includeCurrent,
    }));
    return true;
  },

  refreshPaneWorkSummary: (summarySessionId, paneId, windowStart) => {
    const { ws, negotiatedCapabilities } = get();
    if (!negotiatedCapabilities.has("pane_work_summary_v1")) return false;
    if (!ws || ws.readyState !== WebSocket.OPEN) return false;
    const key = paneWorkSummaryKey(summarySessionId, paneId);
    const existing = get().paneWorkSummaries[key];
    if (existing?.loading) return false;
    set((state) => ({
      paneWorkSummaries: {
        ...state.paneWorkSummaries,
        [key]: {
          summaries: existing?.summaries ?? [],
          availability: existing?.availability ?? "unknown",
          loading: true,
          requestedAt: Date.now(),
        },
      },
    }));
    ws.send(JSON.stringify({
      type: "refresh_pane_work_summary",
      session_id: summarySessionId,
      pane_id: paneId,
      ...(windowStart ? { window_start: windowStart } : {}),
    }));
    return true;
  },

  loadMoreMessages: (pane?: PaneType | number) => {
    const { ws, sessionId, messages, paneMessages, isDualPane, loadingMorePane, hasMoreMessages, paneHasMore } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return;
    }
    if (!sessionId || loadingMorePane) {
      return;
    }

    const paneId = typeof pane === "number"
      ? pane
      : (pane ? normalizePaneId(pane, undefined) : undefined);
    const paneType = typeof pane === "string" ? pane : legacyPaneType(paneId) as PaneType | undefined;

    let targetMessages: Message[];
    let hasMore: boolean;

    if (isDualPane && paneId) {
      targetMessages = paneMessages[paneId] || [];
      hasMore = paneHasMore[paneId] || false;
    } else {
      targetMessages = messages;
      hasMore = hasMoreMessages;
    }

    if (!hasMore || targetMessages.length === 0) {
      return;
    }

    const oldestMessage = targetMessages.reduce((oldest, msg) =>
      msg.timestamp < oldest.timestamp ? msg : oldest
    );

    set({ loadingMorePane: paneId || null, isLoadingMore: true });

    ws.send(JSON.stringify({
      type: "get_session_messages",
      session_id: sessionId,
      limit: 50,
      before_id: oldestMessage.id,
      pane_type: paneType, // Legacy compat
      pane_id: paneId // New field
    }));
  },

  prependMessages: (newMessages: Message[], hasMore: boolean) => {
    set((state) => ({
      messages: [...newMessages, ...state.messages],
      hasMoreMessages: hasMore,
      isLoadingMore: false
    }));
  },

  sendMessageToPane: (text: string, pane: PaneType | number): { success: boolean; error?: string } => {
    const { ws, sessionId, isAttached, paneConfigs } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      console.error("WebSocket not connected");
      return { success: false, error: "Not connected to server" };
    }

    if (!isAttached) {
      console.error("Session is not active");
      return { success: false, error: "Session is not active. Start the CLI to send messages." };
    }

    const paneId = typeof pane === "number" ? pane : normalizePaneId(pane, undefined);
    const paneType = legacyPaneType(paneId) || (typeof pane === "string" ? pane : undefined);
    const paneConfig = paneId == null
      ? undefined
      : paneConfigs.find((candidate) => candidate.pane_id === paneId);
    if (paneConfig && isRetiredPiProvider(paneConfig.provider)) {
      return { success: false, error: `${PI_RETIRED_MESSAGE} This tab is read-only.` };
    }
    if (paneConfig && isRetiredProviderModel(paneConfig.provider, paneConfig.model)) {
      return {
        success: false,
        error: "This pane uses a retired provider and is read-only.",
      };
    }
    if (paneConfig?.mode === "deadloop" || pane === "deadloop") {
      return { success: false, error: "Earlier bot conversations are read-only. Create an explicitly approved worker instead." };
    }

    // One shared id for the optimistic placeholder + the pending-send
    // queue entry — lets the `user_input` ack handler strip the
    // optimistic prefix AND remove the pending entry in one shot.
    const sendId = generateId();

    // Optimistic local render: drop the message into the pane immediately so
    // the user sees it without waiting for the server's user_input bounce.
    // The "optimistic-" id prefix is the dedupe handshake — the user_input
    // handler claims the matching slot and strips the prefix instead of
    // pushing a duplicate.
    if (paneId != null) {
      const optimisticMsg: Message = {
        id: `optimistic-${sendId}`,
        role: "user",
        content: text,
        timestamp: new Date(),
        outputType: { type: "text" },
      };
      get().addMessageToPane(optimisticMsg, pane);
    }

    // Enqueue into the pending-send queue BEFORE the WS send. If the WS
    // is silently stale (readyState OPEN but TCP dead), ws.send drops
    // the frame and the heartbeat watchdog reconnects within ~35s —
    // flushPendingSends will retransmit on the new socket. Persisted to
    // localStorage so a page refresh during the dead window doesn't
    // also lose the typed input.
    if (sessionId) {
      const entry: PendingSend = {
        id: sendId,
        sessionId,
        paneId: typeof paneId === "number" ? paneId : null,
        paneType,
        text,
        createdAt: Date.now(),
        attempts: 1,
      };
      const nextPending = [...get().pendingSends, entry];
      savePendingSends(nextPending);
      set({ pendingSends: nextPending });

      // First-line retry: a server echo for a healthy WS lands in well
      // under a second. If 3s pass without one, retransmit on the same
      // WS — covers the rare case of a single dropped frame on an
      // otherwise alive connection. If the WS is genuinely dead, the
      // retry also goes to the void and the heartbeat watchdog
      // (5s/10s) will close + reconnect, at which point
      // flushPendingSends replays from localStorage.
      setTimeout(() => {
        const entry = get().pendingSends.find((p) => p.id === sendId);
        if (!entry || entry.attempts >= 3) return;
        const curWs = get().ws;
        if (!curWs || curWs.readyState !== WebSocket.OPEN) return;
        try {
          curWs.send(
            JSON.stringify({
              type: "input",
              session_id: entry.sessionId,
              text: entry.text,
              pane_type: entry.paneType,
              pane_id: entry.paneId,
              client_msg_id: entry.id,
            }),
          );
          console.warn(`[pending-send] no ack for ${sendId} in 3s — retransmit attempt ${entry.attempts + 1}`);
          set((state) => {
            const next = state.pendingSends.map((p) =>
              p.id === sendId ? { ...p, attempts: p.attempts + 1 } : p,
            );
            savePendingSends(next);
            return { pendingSends: next };
          });
        } catch {
          // ignore — onclose will trigger reconnect path
        }
      }, 3_000);

      // Secondary safety net: if neither the original send nor the +3s
      // retry got acked within 15s (e.g. dead WS that hadn't yet
      // tripped the watchdog when we sent, plus reconnect-and-replay
      // still slow), fire a tail catchup so any response sitting on
      // the server shows up.
      setTimeout(() => {
        const stillPending = get().pendingSends.some((p) => p.id === sendId);
        if (stillPending) {
          requestCatchupIfNeeded(get, sessionId);
        }
      }, 15_000);
    }

    ws.send(JSON.stringify({
      type: "input",
      session_id: sessionId,
      text,
      pane_type: paneType, // Legacy compat: must be "deadloop" or "interactive"
      pane_id: paneId,
      // Idempotency key: retransmits (3s retry / reconnect replay) carry
      // the same id so the server drops them instead of double-storing.
      client_msg_id: sendId,
    }));
    return { success: true };
  },

  addMessageToPane: (message: Message, pane: PaneType | number) => {
    const paneId = typeof pane === "number" ? pane : (normalizePaneId(pane, undefined) ?? 0);
    const key = paneKey(paneId);
    set((state) => {
      const current = state.paneMessages[key] || [];
      const newPaneMessages = { ...state.paneMessages, [key]: [...current, message] };
      return {
        paneMessages: newPaneMessages,
        // Legacy compat
        deadloopMessages: newPaneMessages[paneKey(PANE_ID_DEADLOOP)] || [],
        interactiveMessages: newPaneMessages[paneKey(PANE_ID_INTERACTIVE)] || [],
      };
    });
  },

  startAutoRefresh: () => {
    const { refreshInterval } = get();
    if (refreshInterval) return;

    const interval = setInterval(() => {
      const { ws, connected, sessionId, isAttached, cliClients } = get();

      if (ws && ws.readyState !== WebSocket.OPEN) {
        storeDebugLog("WebSocket not in OPEN state, triggering reconnect...");
        set({ connected: false, ws: null, isAttached: false, reconnectAttempts: 0 });
        get().connect();
        return;
      }

      if (!connected) return;

      get().refreshCliClients();
      get().listMachines();
      get().listSessions();

      if (sessionId && !isAttached) {
        const activeClient = cliClients.find(c => c.activeSession === sessionId);
        if (activeClient) {
          get().attachSession(sessionId);
        }
      }
    }, 3000);

    set({ refreshInterval: interval });
  },

  stopAutoRefresh: () => {
    const { refreshInterval } = get();
    if (refreshInterval) {
      clearInterval(refreshInterval);
      set({ refreshInterval: null });
    }
  },

  pausePane: (paneId: number) => {
    const { ws, sessionId } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "pause_pane", session_id: sessionId, pane_id: paneId }));
    }
  },

  resumePane: (paneId: number) => {
    const { ws, sessionId, paneConfigs, showToast } = get();
    const pane = paneConfigs.find((candidate) => candidate.pane_id === paneId);
    if (pane && isRetiredPiProvider(pane.provider)) {
      showToast(PI_RETIRED_MESSAGE, "error");
      return;
    }
    if (pane && isRetiredProviderModel(pane.provider, pane.model)) {
      showToast("This pane uses a retired provider and cannot be resumed", "error");
      return;
    }
    if (pane?.mode === "deadloop") {
      showToast("Legacy bots cannot be resumed. Create and approve a new autonomous worker independently.", "error");
      return;
    }
    // No policy check: the allowlist decides what may be created, and this
    // pane exists. A pane an older `.apas` marked managed is an ordinary pane.
    if (!sessionId || !pane) {
      showToast("This tab is no longer open, so it cannot be resumed", "error");
      return;
    }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "resume_pane", session_id: sessionId, pane_id: paneId }));
    }
  },

  rebootPane: (paneId: number) => {
    const { ws, sessionId, paneConfigs, showToast } = get();
    const pane = paneConfigs.find((candidate) => candidate.pane_id === paneId);
    if (pane && isRetiredPiProvider(pane.provider)) {
      showToast(PI_RETIRED_MESSAGE, "error");
      return;
    }
    if (pane && isRetiredProviderModel(pane.provider, pane.model)) {
      showToast("This pane uses a retired provider and cannot be rebooted", "error");
      return;
    }
    if (pane?.mode === "deadloop") {
      showToast("Legacy bots cannot be restored. Create and approve a new autonomous worker independently.", "error");
      return;
    }
    // Existing pane: never the allowlist, and nothing for a managed marker.
    if (!sessionId || !pane) {
      showToast("This tab is no longer open, so it cannot be rebooted", "error");
      return;
    }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "reboot_pane", session_id: sessionId, pane_id: paneId }));
    }
  },

  addPane: (
    provider: string,
    mode: string,
    label?: string,
    prompt?: string,
    model?: string,
    isolatedWorktree?: boolean,
    initialRole?: {
      role?: string;
      goal?: string;
      backstory?: string;
      planReviewMode?: PlanReviewMode;
    },
    /** A leftover of the removed team mode. It is still sent, because the
     *  wire keeps the field, and it decides nothing here or on the server.
     *  No caller passes true. */
    managed: boolean = false,
    /** "terminal" hosts the provider's real TUI on a pty instead of the
     *  headless stream-json worker, and is the only kind that can be
     *  created. Its `managed` is always sent false. */
    kind: PaneKind = "agent",
    /** Machine whose instance runs the tab; absent = the primary. */
    machineId?: string,
    /** The named Codex instance the tab runs on; absent = Default. */
    codexInstance?: string,
  ) => {
    const state = get();
    const { ws, sessionId } = state;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return { success: false, error: "Not connected to server" };
    }
    if (!sessionId) {
      return { success: false, error: "No session selected" };
    }
    const spec: AddPaneSpec = {
      provider,
      mode,
      label,
      prompt,
      model,
      isolatedWorktree,
      initialRole,
      managed,
      kind,
      codexInstance,
    };
    const refusal = newTabRefusal(state, sessionId, spec, machineId);
    if (refusal) return { success: false, error: refusal };
    return sendAddPane(set, get, sessionId, spec, machineId);
  },

  cloneAndAddPane: (target: CloneAndAddPaneTarget, pane: AddPaneSpec) => {
    const state = get();
    const { ws, sessionId } = state;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return { success: false, error: "Not connected to server" };
    }
    if (!sessionId) {
      return { success: false, error: "No session selected" };
    }
    if (!state.negotiatedCapabilities.has(PROJECT_INSTANCES_CAPABILITY)) {
      return { success: false, error: "Cloning onto another machine needs a newer APAS server." };
    }
    if (!target.gitRemote.trim()) {
      return { success: false, error: "This project has no repository to clone." };
    }
    // An older server or daemon would ignore the join and create a separate
    // project, so only a connected daemon that advertises instances is asked.
    const entry = state.machines.find((candidate) => candidate.machine.machineId === target.machineId);
    if (!entry || entry.clusterAccess === "member") {
      return { success: false, error: "Only your own machines can clone this project." };
    }
    const host = entry.machine.hostname;
    if (!entry.daemonConnected) {
      return { success: false, error: `${host} is offline.` };
    }
    if (!entry.projectInstancesAvailable) {
      return { success: false, error: `Reboot ${host} to update it before cloning onto it.` };
    }
    const session = state.sessions.find((candidate) => candidate.id === sessionId);
    const joinProjectId = session?.projectId ?? sessionId;
    // One instance per machine: a second checkout there would be a second
    // copy of the same project on one host.
    if (entry.projects.some((project) => project.projectId === joinProjectId)) {
      return { success: false, error: `${host} already has this project. Add the tab there instead.` };
    }
    const refusal = newTabRefusal(state, sessionId, pane, target.machineId);
    if (refusal) return { success: false, error: refusal };

    const requestId = generateId();
    try {
      ws.send(JSON.stringify({
        type: "create_project_instance",
        machine_id: target.machineId,
        git_remote: target.gitRemote,
        instance_name: target.instanceName,
        // Joining creates no branch; the field is required on the wire.
        branch: "",
        clone_url: target.cloneUrl || undefined,
        base_path: target.basePath || undefined,
        request_id: requestId,
        join_project_id: joinProjectId,
      }));
    } catch {
      return { success: false, error: "The clone request could not be sent. Try again." };
    }
    const now = Date.now();
    set((current) => ({
      addPaneRequests: {
        ...current.addPaneRequests,
        [requestId]: {
          requestId,
          cloneRequestId: requestId,
          sessionId,
          machineId: target.machineId,
          hostname: host,
          status: "cloning",
          provider: pane.provider,
          kind: pane.kind ?? "agent",
          label: pane.label || undefined,
          startedAt: now,
          updatedAt: now,
        },
      },
    }));
    pendingCloneAdds.set(requestId, { joinProjectId, spec: pane });
    addPaneGenerations.set(requestId, wsGeneration);
    scheduleAddPaneTimer(requestId, ADD_PANE_CLONE_TIMEOUT_MS, () =>
      expireAddPaneRequest(set, get, requestId, "cloning"));
    return { success: true, requestId };
  },

  dismissAddPaneRequest: (requestId: string) => {
    set((state) => {
      const request = state.addPaneRequests[requestId];
      // An in-flight launch keeps its record so its answer has somewhere to
      // land; it becomes dismissable once it is final.
      if (!request || IN_FLIGHT_ADD_PANE_STATUSES.has(request.status)) return {};
      return {
        addPaneRequests: withoutAddPaneRequests(
          state.addPaneRequests,
          (candidate) => candidate.requestId === requestId,
        ),
      };
    });
  },

  removePane: (paneId: number, cleanupAction?: PaneCleanupAction) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      const payload: Record<string, unknown> = { type: "remove_pane", session_id: get().sessionId, pane_id: paneId };
      if (cleanupAction) {
        payload.cleanup_action = cleanupAction;
      }
      ws.send(JSON.stringify(payload));
    }
  },

  requestPaneDiff: (paneId: number) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "request_pane_diff", session_id: get().sessionId, pane_id: paneId }));
    }
  },

  createPanePr: (paneId: number) => {
    const { ws, showToast } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "create_pr", session_id: get().sessionId, pane_id: paneId }));
      showToast("Pushing branch + creating PR…", "info");
    } else {
      showToast("Not connected — cannot create PR", "error");
    }
  },

  updateProjectFlags: (flags) => {
    const { ws, sessionId, showToast } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      showToast("Not connected — cannot update flags", "error");
      return;
    }
    ws.send(
      JSON.stringify({
        type: "update_project_operations",
        session_id: get().sessionId,
        auto_approve_todos: flags.autoApproveTodos,
        auto_merge_prs: flags.autoMergePrs,
      }),
    );
    // Optimistic local update so the toggle feels instant; the CLI
    // echo (~5s poll cycle) will reconcile if anything diverges.
    if (sessionId) {
      set((state) => ({
        projectFlags: { ...state.projectFlags, [sessionId]: flags },
      }));
    }
  },

  updatePaneRole: (paneId: number, role?: string, goal?: string, backstory?: string) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      const payload: Record<string, unknown> = { type: "update_pane_role", session_id: get().sessionId, pane_id: paneId };
      if (role !== undefined) payload.role = role;
      if (goal !== undefined) payload.goal = goal;
      if (backstory !== undefined) payload.backstory = backstory;
      ws.send(JSON.stringify(payload));
    }
  },

  answerPlanReview: (toolUseId: string, approve: boolean) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "plan_review_answer", session_id: get().sessionId, tool_use_id: toolUseId, approve }));
    }
    // Optimistically drop the pending item — CLI will send the control_response
    // regardless, and re-rendering it would confuse the user.
    set((state) => ({
      planReviewPending: state.planReviewPending.filter((p) => p.toolUseId !== toolUseId),
    }));
  },

  updatePaneReviewMode: (paneId: number, mode: PlanReviewMode) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "update_pane_review_mode", session_id: get().sessionId, pane_id: paneId, mode }));
    }
  },

  updatePaneManualMode: (paneId: number, manualMode: boolean) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({
        type: "update_pane_manual_mode",
        session_id: get().sessionId,
        pane_id: paneId,
        manual_mode: manualMode,
      }));
    }
  },

  /** Ask the server to replay this terminal pane's scrollback. Answered
   *  from the server's ring buffer, so it lands even if the CLI is
   *  mid-reconnect. */
  attachTerminal: (paneId: number) => {
    const { ws, sessionId } = get();
    if (!sessionId || !ws || ws.readyState !== WebSocket.OPEN) return;
    if (sessionProjectIsBeingDeleted(get())) return;
    ws.send(JSON.stringify({
      type: "terminal_attach",
      session_id: sessionId,
      pane_id: paneId,
    }));
  },

  /** Forward keystrokes to the pane's pty. */
  sendTerminalInput: (paneId: number, data: string) => {
    const { ws, sessionId, paneConfigs } = get();
    if (!sessionId || !ws || ws.readyState !== WebSocket.OPEN) return;
    if (sessionProjectIsBeingDeleted(get())) return;
    // A retired provider's tab (a saved Pi tab) has no terminal to type into.
    const pane = paneConfigs.find((candidate) => candidate.pane_id === paneId);
    if (pane && isRetiredProviderModel(pane.provider, pane.model)) return;
    // xterm hands us a JS string whose code units are the input bytes
    // (it does its own UTF-8 encoding), so treat it as binary here.
    const bytes = new Uint8Array(data.length);
    for (let i = 0; i < data.length; i++) bytes[i] = data.charCodeAt(i) & 0xff;
    ws.send(JSON.stringify({
      type: "terminal_input",
      session_id: sessionId,
      pane_id: paneId,
      data_b64: encodeBase64(bytes),
    }));
  },

  sendTerminalConversationMessage: (paneId: number, text: string) => {
    const { ws, sessionId, isAttached, paneConfigs } = get();
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return { success: false, error: "Not connected to server" };
    }
    if (!sessionId || !isAttached) {
      return { success: false, error: "Session is not active. Start the CLI to send messages." };
    }
    // The same refusals `sendMessageToPane` gives. A retired provider's tab
    // has no agent, so a message sent to it would stay unconfirmed forever.
    const paneConfig = paneConfigs.find((candidate) => candidate.pane_id === paneId);
    if (paneConfig && isRetiredPiProvider(paneConfig.provider)) {
      return { success: false, error: `${PI_RETIRED_MESSAGE} This tab is read-only.` };
    }
    if (paneConfig && isRetiredProviderModel(paneConfig.provider, paneConfig.model)) {
      return {
        success: false,
        error: "This pane uses a retired provider and is read-only.",
      };
    }
    const body = text.trim();
    if (!body) return { success: false, error: "Message cannot be empty" };

    const sendId = generateId();
    const sentAt = Date.now();
    const deliveries = [...get().pendingTerminalDeliveries, {
      id: sendId, sessionId, paneId, text: body, sentAt,
    }];
    saveTerminalDeliveries(deliveries);
    set({ pendingTerminalDeliveries: deliveries });
    get().addMessageToPane({
      id: `optimistic-${sendId}`,
      role: "user",
      content: body,
      timestamp: new Date(),
      outputType: { type: "text" },
    }, paneId);
    ws.send(JSON.stringify({
      type: "terminal_conversation_input",
      session_id: sessionId,
      pane_id: paneId,
      text: body,
      client_msg_id: sendId,
    }));
    return { success: true, sendId };
  },

  dismissTerminalDelivery: (id) => {
    const deliveries = get().pendingTerminalDeliveries.filter((entry) => entry.id !== id);
    saveTerminalDeliveries(deliveries);
    set({ pendingTerminalDeliveries: deliveries });
  },

  /** Tell the pty the viewport size so the hosted TUI re-lays-out. */
  sendTerminalResize: (paneId: number, cols: number, rows: number) => {
    const { ws, sessionId } = get();
    if (!sessionId || !ws || ws.readyState !== WebSocket.OPEN) return;
    if (sessionProjectIsBeingDeleted(get())) return;
    ws.send(JSON.stringify({
      type: "terminal_resize",
      session_id: sessionId,
      pane_id: paneId,
      cols,
      rows,
    }));
  },

  updatePaneLabel: (paneId: number, label: string) => {
    const trimmed = label.trim();
    if (!trimmed) return;
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "update_pane_label", session_id: get().sessionId, pane_id: paneId, label: trimmed }));
    }
    // Optimistic local update — the label sticks in the UI immediately
    // regardless of whether the WS frame lands. mako Claude-6 reported
    // "reboot lost my rename" — either the WS frame was dropped in
    // transit (same class of bug as the AskUserQuestion answer loss)
    // or the CLI acked but a later PaneList refresh clobbered the
    // display. Optimistic + a persistent retry queue means neither
    // path can make the user's rename disappear.
    set((state) => ({
      paneConfigs: state.paneConfigs.map((p) =>
        p.pane_id === paneId ? { ...p, label: trimmed } : p,
      ),
    }));
    // Enqueue for retry-on-reconnect. Mirror pendingSends / pendingAnswers.
    const sessionId = get().sessionId;
    if (sessionId) {
      set((state) => {
        const filtered = state.pendingLabels.filter(
          (p) => !(p.paneId === paneId && p.sessionId === sessionId),
        );
        const next = [
          ...filtered,
          { paneId, label: trimmed, sessionId, createdAt: Date.now(), attempts: 1 },
        ];
        savePendingLabels(next);
        return { pendingLabels: next };
      });
    }
  },

  updatePaneEffort: (paneId: number, effort: string | null) => {
    const { ws, sessionId } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({
        type: "update_pane_effort",
        session_id: sessionId,
        pane_id: paneId,
        effort: effort ?? null,
      }));
    }
  },

  updatePaneModel: (
    paneId: number,
    model: string | null,
    provider?: string | null,
  ) => {
    const { ws, sessionId, paneConfigs, projectPolicies, showToast } = get();
    const pane = paneConfigs.find((candidate) => candidate.pane_id === paneId);
    const desiredProvider = (provider || pane?.provider) as Provider | undefined;
    const policy = sessionId ? projectPolicies[sessionId] : undefined;
    if (pane && isRetiredPiProvider(pane.provider)) {
      // The tab itself is Pi. It cannot become another provider: the server
      // and its CLI refuse the switch too.
      showToast(
        `Tab ${paneId} uses Pi, which is no longer supported. Close it and open an OMP tab.`,
        "error",
      );
      return;
    }
    if (pane && isRetiredPiProvider(desiredProvider)) {
      showToast(PI_RETIRED_MESSAGE, "error");
      return;
    }
    if (
      pane && (
        isRetiredProviderModel(pane.provider, pane.model)
        || isRetiredProviderModel(desiredProvider, model)
      )
    ) {
      showToast("This provider is retired; model and provider switches are disabled", "error");
      return;
    }
    if (!sessionId || !pane || !desiredProvider || !policyAllowsLaunch(
      policy,
      pane.kind ?? "agent",
      desiredProvider,
      model,
    )) {
      showToast("Model switch refused by the current cluster policy", "error");
      return;
    }
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(
        JSON.stringify({
          type: "update_pane_model",
          // Carry session_id so the switch targets the pane the user is
          // viewing, not the connection's drifting last-attached session —
          // which misrouted model changes on mobile. See interruptPane.
          session_id: sessionId,
          pane_id: paneId,
          model: model ?? null,
          // null = keep current provider; only send when explicitly
          // changing (avoids surprise resets on a model-only swap).
          ...(provider !== undefined ? { provider } : {}),
        }),
      );
    }
  },

  interruptPane: (paneId: number) => {
    const { ws, sessionId } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      // Carry session_id so the server can validate/auto-attach this
      // connection to the target session — without it, an interrupt sent
      // right after a reconnect routes by the connection's loosely-tracked
      // "current" session (or is dropped). Matters for "Stop team".
      ws.send(JSON.stringify({ type: "interrupt_pane", session_id: sessionId, pane_id: paneId }));
    }
  },

  controlPaneAutopilot: (sessionId, paneId, action) => {
    const state = get();
    if (!state.negotiatedCapabilities.has(TAB_AUTOPILOT_CAPABILITY)) {
      return { success: false, error: "This APAS server does not support autopilot." };
    }
    const { ws } = state;
    // Nothing is queued for a later connection: a start that arrives minutes
    // after it was asked for is not what the person asked for.
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return { success: false, error: AUTOPILOT_OFFLINE_TEXT };
    }
    const requestId = generateId();
    try {
      ws.send(JSON.stringify({
        type: "control_pane_autopilot",
        session_id: sessionId,
        pane_id: paneId,
        request_id: requestId,
        action,
      }));
    } catch {
      return { success: false, error: "The autopilot request could not be sent. Try again." };
    }
    set((current) => ({
      autopilotRequests: {
        ...current.autopilotRequests,
        [requestId]: {
          requestId,
          sessionId,
          paneId,
          kind: autopilotRequestKind(action),
          status: "pending",
          sentAt: Date.now(),
        },
      },
    }));
    autopilotRequestGenerations.set(requestId, wsGeneration);
    scheduleAutopilotRequestTimer(requestId, AUTOPILOT_RECEIPT_TIMEOUT_MS, () =>
      markAutopilotRequestsUnconfirmed(set, "timeout", (request) =>
        request.requestId === requestId && request.status === "pending"));
    return { success: true, requestId };
  },

  dismissAutopilotRequest: (requestId) => {
    set((state) => {
      const autopilotRequests = withoutAutopilotRequests(state.autopilotRequests, (request) =>
        request.requestId === requestId && request.status !== "pending" && request.status !== "accepted");
      return autopilotRequests === state.autopilotRequests ? {} : { autopilotRequests };
    });
  },

  updateAutopilotPrompts: (sessionId, change) => {
    const state = get();
    if (!state.negotiatedCapabilities.has(PROJECT_AUTOPILOT_PROMPTS_CAPABILITY)) {
      return { success: false, error: "This APAS server cannot save prompts." };
    }
    const { ws } = state;
    // Nothing is queued for a later connection, as with autopilot requests.
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return { success: false, error: AUTOPILOT_OFFLINE_TEXT };
    }
    const requestId = generateId();
    try {
      ws.send(JSON.stringify({
        type: "update_autopilot_prompts",
        session_id: sessionId,
        request_id: requestId,
        change,
      }));
    } catch {
      return { success: false, error: "The change could not be sent. Try again." };
    }
    set((current) => ({
      autopilotPromptRequests: {
        ...current.autopilotPromptRequests,
        [requestId]: { requestId, sessionId, change, status: "pending", sentAt: Date.now() },
      },
    }));
    autopilotPromptRequestGenerations.set(requestId, wsGeneration);
    clearAutopilotPromptRequestTimer(requestId);
    const timer = setTimeout(() => {
      autopilotPromptRequestTimers.delete(requestId);
      markAutopilotPromptRequestsUnconfirmed(set, "timeout", (request) =>
        request.requestId === requestId && request.status === "pending");
    }, AUTOPILOT_PROMPTS_RECEIPT_TIMEOUT_MS);
    // Node-based component tests should not stay alive solely for this UI timer.
    (timer as unknown as { unref?: () => void }).unref?.();
    autopilotPromptRequestTimers.set(requestId, timer);
    return { success: true, requestId };
  },

  changeCodexInstance: (machineId, sessionId, action) => {
    const state = get();
    if (!state.negotiatedCapabilities.has(CODEX_INSTANCES_CAPABILITY)) {
      return { success: false, error: "This APAS server does not support named Codex logins." };
    }
    let checked = action;
    if (action.type === "add" || action.type === "rename") {
      const { name, error } = normalizeCodexInstanceName(action.name);
      if (error !== undefined) return { success: false, error };
      checked = { ...action, name };
    }
    const { ws } = state;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      return { success: false, error: NOTHING_SENT_TEXT };
    }
    const requestId = generateId();
    try {
      ws.send(JSON.stringify({
        type: "change_codex_instance",
        machine_id: machineId,
        session_id: sessionId || undefined,
        request_id: requestId,
        action: checked,
      }));
    } catch {
      return { success: false, error: "The change could not be sent. Try again." };
    }
    set((current) => ({
      codexInstanceRequests: {
        ...current.codexInstanceRequests,
        [requestId]: {
          requestId,
          machineId,
          action: checked,
          status: "pending",
          instanceId: "instance_id" in checked && typeof checked.instance_id === "string" ? checked.instance_id : undefined,
          sentAt: Date.now(),
        },
      },
    }));
    codexInstanceRequestGenerations.set(requestId, wsGeneration);
    const timer = setTimeout(() => {
      codexInstanceRequestTimers.delete(requestId);
      markCodexInstanceRequestsUnconfirmed(set, "timeout", (request) => request.requestId === requestId);
    }, CODEX_INSTANCE_RECEIPT_TIMEOUT_MS);
    // Node-based component tests should not stay alive solely for this UI timer.
    (timer as unknown as { unref?: () => void }).unref?.();
    codexInstanceRequestTimers.set(requestId, timer);
    return { success: true, requestId };
  },

  dismissCodexInstanceRequest: (requestId) => {
    set((state) => {
      const codexInstanceRequests = withoutCodexInstanceRequests(state.codexInstanceRequests, (request) =>
        request.requestId === requestId && request.status !== "pending");
      return codexInstanceRequests === state.codexInstanceRequests ? {} : { codexInstanceRequests };
    });
  },

  reorderPanes: (paneIds: number[]) => {
    const { ws } = get();
    if (ws && ws.readyState === WebSocket.OPEN) {
      ws.send(JSON.stringify({ type: "reorder_panes", session_id: get().sessionId, pane_ids: paneIds }));
    }
  },


  /// Reboot the daemon on one machine.
  ///
  /// Targeted by machine id rather than through a project: a daemon is
  /// per-machine, and a machine running nothing still has one. The server
  /// authorizes the machine against the ones this account can reach and
  /// reports an offline daemon rather than silently dropping the request.
  rebootDaemon: (machineId: string) => {
    if (!machineId) return;
    get().rebootDaemons([machineId]);
  },

  rebootDaemons: (machineIds: string[]) => {
    const { ws, showToast } = get();
    const uniqueMachineIds = [...new Set(machineIds.filter(Boolean))];
    if (uniqueMachineIds.length === 0) return;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      showToast(
        uniqueMachineIds.length === 1
          ? "Not connected — reboot the daemon manually on the machine"
          : "Not connected — reboot the daemons manually on the machines",
        "error",
      );
      return;
    }
    try {
      for (const machineId of uniqueMachineIds) {
        ws.send(JSON.stringify({ type: "reboot_daemon", machine_id: machineId }));
      }
      showToast(
        uniqueMachineIds.length === 1
          ? "Daemon reboot requested"
          : `Reboot requested for ${uniqueMachineIds.length} daemons`,
        "info",
      );
    } catch {
      showToast(
        uniqueMachineIds.length === 1
          ? "The reboot request could not be sent"
          : "One or more reboot requests could not be sent",
        "error",
      );
    }
  },

  rebootCli: (machineId?: string) => {
    const state = get();
    const {
      ws,
      sessionId,
      paneConfigs,
      projectPolicies,
      showToast,
    } = state;
    if (machineId && !state.negotiatedCapabilities.has(PROJECT_INSTANCES_CAPABILITY)) {
      showToast("Rebooting one of several machines needs a newer APAS server", "error");
      return null;
    }
    const policy = sessionId ? projectPolicies[sessionId] : undefined;
    // A reboot relaunches only the panes of the instance it reaches: the named
    // machine's, else the primary's. Panes of other machines are untouched.
    const instances = selectSessionInstances(state, sessionId);
    const targetMachineId = machineId ?? primaryInstance(instances)?.machineId;
    const affectedPanes = targetMachineId
      ? paneConfigs.filter((pane) =>
        (pane.machine_id ?? resolvePaneInstance(pane, instances, state.machines)?.machineId)
          === targetMachineId)
      : paneConfigs;
    if (!policy || affectedPanes.some((pane) =>
      !policyAllowsLaunch(policy, pane.kind ?? "agent", pane.provider, pane.model)
    )) {
      showToast("CLI reboot refused because one or more panes are outside cluster policy", "error");
      return null;
    }
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      showToast("Not connected — reboot the CLI manually on the project host", "error");
      return null;
    }
    // A new CLI publishes an inventory on attach. Use the correlated path so
    // progress and preservation outcomes remain visible across navigation.
    if (selectCliLifecycleInventory(state, sessionId, machineId)) {
      return sendCliLifecycleRequest(get, set, "reboot_cli", machineId);
    }
    // Mixed-version rollout: old CLIs retain the explicit legacy reboot path.
    // Reconnect never uses this fallback because it would be destructive.
    try {
      ws.send(JSON.stringify({
        type: "reboot_cli",
        session_id: get().sessionId,
        machine_id: machineId || undefined,
      }));
    } catch {
      showToast("The reboot request could not be sent — reboot the CLI manually on the project host", "error");
    }
    return null;
  },

}));

// Every change to the launch list reaches this tab's session storage, from
// whichever of the many places sets it, so a reload can report what it cut
// off instead of forgetting it.
useStore.subscribe((state, previous) => {
  if (state.addPaneRequests !== previous.addPaneRequests) saveAddPaneRequests(state.addPaneRequests);
});

// Hydrate the per-session message snapshots from IndexedDB on app boot.
// Runs once at module load; until it resolves, the in-memory cache is
// empty and tab switches fall back to the server fetch. Once hydrated,
// subsequent tab switches (and reloads, since the data survives) become
// instant. New entries written during the hydration window are merged
// rather than overwritten — the in-memory write wins on conflict, since
// it reflects the freshest state the user just saw.
if (typeof window !== "undefined") {
  loadAllSnapshotsIdb().then((diskCache) => {
    if (diskCache.size === 0) return;
    let newKeys: string[] = [];
    useStore.setState((state) => {
      const merged = new Map(diskCache);
      for (const [k, v] of state.sessionCache) {
        merged.set(k, v); // in-memory wins
      }
      newKeys = Array.from(diskCache.keys()).filter((k) => !state.sessionCache.has(k));
      // Seed the catchup watermark from each persisted entry. Without
      // this, a hydrated tab has no `sessionLastCreatedAt[sid]`, so the
      // first attach-after-load skips its catchup query and the user
      // sees stale messages until they hit refresh. In-memory wins on
      // conflict (it can only be newer).
      const seededLast = new Map(state.sessionLastCreatedAt);
      for (const [k, v] of diskCache) {
        if (!v.lastCreatedAt) continue;
        const existing = seededLast.get(k);
        if (!existing || v.lastCreatedAt > existing) {
          seededLast.set(k, v.lastCreatedAt);
        }
      }
      // Reseed per-pane watermarks so the first post-reload catchup uses
      // the precise per-pane form (get_messages_per_pane_after) rather
      // than the session-level MIN cutoff — the MIN is dragged into the
      // past by any long-idle pane, and the server's single-cutoff catchup
      // is capped at 500 rows across all panes, so an active pane's newest
      // messages can fall outside it and never repaint. In-memory wins on
      // conflict (it's strictly fresher for panes seen this page load).
      const seededPane = new Map(state.paneLastCreatedAt);
      for (const [k, v] of diskCache) {
        if (!v.paneLastCreatedAt) continue;
        const mergedPane = new Map(seededPane.get(k) ?? new Map<number, string>());
        for (const [pidStr, ts] of Object.entries(v.paneLastCreatedAt)) {
          const pid = Number(pidStr);
          if (!Number.isFinite(pid)) continue;
          const prev = mergedPane.get(pid);
          if (!prev || ts > prev) mergedPane.set(pid, ts);
        }
        if (mergedPane.size > 0) seededPane.set(k, mergedPane);
      }
      return {
        sessionCache: merged,
        sessionLastCreatedAt: seededLast,
        paneLastCreatedAt: seededPane,
      };
    });
    // Native results in cached history remain authoritative even when catchup
    // starts after them. Cached bridge metadata alone never enables an answer.
    for (const snapshot of diskCache.values()) {
      for (const messages of [snapshot.messages, ...Object.values(snapshot.paneMessages)]) {
        for (const message of messages) {
          if (message.outputType?.type === "tool_result") reconcileOmpQuestion(useStore.setState, message);
        }
      }
    }
    // Race fix: if `attachSession` already fired for the current
    // session before IDB hydration completed, it read an empty
    // sessionCache and set paneMessages / messages to []. Now that
    // the snapshot is loaded, restore it so the user sees their
    // data without having to switch tabs or refresh. Skip if the
    // user already typed / received something into this session
    // (don't clobber live state).
    {
      const state = useStore.getState();
      if (state.sessionId) {
        const cached = diskCache.get(state.sessionId);
        const isEmpty =
          state.messages.length === 0 &&
          Object.keys(state.paneMessages).length === 0;
        if (cached && isEmpty) {
          // The live PaneList may already have arrived even though
          // messages haven't (attach sends PaneList alongside the
          // SessionMessages read) — never overwrite fresh pane state
          // with the snapshot's, which can carry modes from a CLI
          // boot ago (stale "deadloop" rendering bot UI on a pane
          // the CLI restored as interactive).
          useStore.setState({
            messages: cached.messages,
            paneMessages: cached.paneMessages,
            paneHasMore: cached.paneHasMore,
            paneConfigs: state.paneListReceived
              ? state.paneConfigs
              : cached.paneConfigs,
            paneListReceived:
              state.paneListReceived || cached.paneListReceived === true,
            paneModes: state.paneListReceived
              ? state.paneModes
              : Object.keys(state.paneModes).length > 0
                ? state.paneModes
                : cached.paneModes,
            hasMoreMessages: cached.hasMoreMessages,
            isDualPane: cached.isDualPane,
            answeredQuestions: cached.answeredQuestions,
            deadloopMessages:
              cached.paneMessages[paneKey(PANE_ID_DEADLOOP)] ?? [],
            interactiveMessages:
              cached.paneMessages[paneKey(PANE_ID_INTERACTIVE)] ?? [],
          });
        }
        // Catchup gap fix: fire the current session's catchup once the
        // per-pane watermarks are (re)seeded above — whether or not the
        // isEmpty restore ran. Two reload orderings otherwise leave an
        // actively-updating pane frozen at its cached tail: (1) attach saw
        // an empty cache and skipped its own catchup, then a live
        // stream_message beat hydration so `isEmpty` is now false and the
        // restore+catchup above is skipped; (2) attach restored a stale
        // cache whose tail predates messages that landed while the tab was
        // closed. With per-pane watermarks now persisted the catchup is
        // precise (get_messages_per_pane_after) and dedupes by id, so
        // firing it here is safe even when nothing was missed.
        requestCatchupIfNeeded(useStore.getState, state.sessionId);
      }
    }
    // If the WS is already authenticated, subscribe to the freshly-
    // hydrated sessions so the server starts pushing for them too.
    // (If hydration beat auth, the "authenticated" handler will do
    // this pass itself.)
    const state = useStore.getState();
    const ws = state.ws;
    if (state.isAuthenticated && ws && ws.readyState === WebSocket.OPEN) {
      const currentSid = state.sessionId;
      for (const sid of newKeys) {
        if (sid === currentSid) continue;
        ws.send(JSON.stringify({ type: "attach_session", session_id: sid }));
      }
    }
  });

  // Auto-snapshot the *active* session to IDB whenever its data
  // changes. attachSession only snapshots on switch-away, so without
  // this the currently-viewed session is never persisted — and a
  // hard refresh comes back to an empty pane until the server's
  // session_messages reply lands. Debounced 1s so a burst of
  // stream_messages doesn't hammer IDB.
  let snapshotTimer: ReturnType<typeof setTimeout> | null = null;
  useStore.subscribe((state, prev) => {
    if (!state.sessionId) return;
    if (
      state.sessionId === prev.sessionId &&
      state.paneMessages === prev.paneMessages &&
      state.messages === prev.messages &&
      state.paneConfigs === prev.paneConfigs &&
      state.paneHasMore === prev.paneHasMore &&
      state.paneModes === prev.paneModes
    ) {
      return;
    }
    const hasAnyData =
      state.messages.length > 0 || Object.keys(state.paneMessages).length > 0;
    if (!hasAnyData) return;
    if (snapshotTimer) clearTimeout(snapshotTimer);
    snapshotTimer = setTimeout(() => {
      snapshotTimer = null;
      const cur = useStore.getState();
      const sid = cur.sessionId;
      if (!sid) return;
      const entry: SessionCacheEntry = {
        messages: cur.messages,
        paneMessages: cur.paneMessages,
        paneHasMore: cur.paneHasMore,
        paneConfigs: cur.paneConfigs,
        paneListReceived: cur.paneListReceived,
        paneModes: cur.paneModes,
        hasMoreMessages: cur.hasMoreMessages,
        isDualPane: cur.isDualPane,
        answeredQuestions: cur.answeredQuestions,
        cachedAt: Date.now(),
        lastCreatedAt: cur.sessionLastCreatedAt.get(sid),
        paneLastCreatedAt: paneWatermarksToRecord(cur.paneLastCreatedAt.get(sid)),
      };
      saveSnapshotIdb(sid, entry);
    }, 1_000);
  });
}

// Helper function to route messages to correct array based on pane_id
function updatePaneModeHint(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState,
  rawPaneType: string | undefined,
  rawPaneId: number | string | undefined,
) {
  const modeHint = normalizePaneModeHint(rawPaneType);
  if (!modeHint) return;
  const paneId = normalizePaneId(rawPaneType, normalizeRawPaneId(rawPaneId));
  if (!paneId) return;
  const key = paneKey(paneId);
  set((state) => {
    const paneModes = mergePaneModeHints(state, { [key]: modeHint });
    return paneModes === state.paneModes ? {} : { paneModes };
  });
}

function authoritativePaneMode(
  state: Pick<AppState, "paneConfigs">,
  key: string,
): PaneType | undefined {
  const paneId = Number.parseInt(key, 10);
  if (!Number.isFinite(paneId)) return undefined;
  return state.paneConfigs.find((pane) => pane.pane_id === paneId)?.mode;
}

function mergePaneModeHints(
  state: Pick<AppState, "paneConfigs" | "paneModes">,
  paneModeHints: Record<string, PaneType>,
): Record<string, PaneType> {
  let next = state.paneModes;
  for (const [key, hintedMode] of Object.entries(paneModeHints)) {
    const mode = authoritativePaneMode(state, key) ?? hintedMode;
    if (next[key] === mode) continue;
    if (next === state.paneModes) next = { ...state.paneModes };
    next[key] = mode;
  }
  return next;
}

/// Append `message` to the in-memory `sessionCache` entry for a session
/// that isn't currently being viewed. Used to keep background tabs live
/// while the user is on a different project, so the moment they switch
/// they see exactly what claude did while they were away. No-op if the
/// session isn't already cached (we don't synthesize a snapshot for a
/// session we've never seen).
///
/// `serverCreatedAt` lets us advance the cache entry's `lastCreatedAt`
/// watermark alongside the message — important so a tab kept open while
/// background updates roll in still has an accurate watermark when the
/// page eventually reloads (otherwise the IDB snapshot reflects a much
/// older state than the visible messages do).
function appendToCachedSession(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  msgSessionId: string,
  message: Message,
  rawPaneType: string | undefined,
  rawPaneId: number | string | undefined,
  serverCreatedAt?: string,
) {
  const paneId = normalizePaneId(rawPaneType, normalizeRawPaneId(rawPaneId));
  set((state) => {
    const existing = state.sessionCache.get(msgSessionId);
    if (!existing) return {};
    const nextLastCreatedAt =
      serverCreatedAt &&
      (!existing.lastCreatedAt || serverCreatedAt > existing.lastCreatedAt)
        ? serverCreatedAt
        : existing.lastCreatedAt;
    // Advance this pane's persisted watermark in lockstep with the
    // appended message so a later reload catchup for this (background)
    // session asks only for messages AFTER it. Without this, the server
    // would re-send it, and because live messages carry client-generated
    // ids that don't match the storage id, the by-id dedupe couldn't drop
    // the duplicate.
    let nextPaneLastCreatedAt = existing.paneLastCreatedAt;
    if (paneId && serverCreatedAt) {
      const pk = String(paneId);
      const prev = existing.paneLastCreatedAt?.[pk];
      if (!prev || serverCreatedAt > prev) {
        nextPaneLastCreatedAt = {
          ...(existing.paneLastCreatedAt ?? {}),
          [pk]: serverCreatedAt,
        };
      }
    }
    let next: SessionCacheEntry;
    if (paneId) {
      const key = paneKey(paneId);
      const current = existing.paneMessages[key] || [];
      next = {
        ...existing,
        paneMessages: { ...existing.paneMessages, [key]: mergeOmpQuestionMessages(current, message) },
        isDualPane: true,
        cachedAt: Date.now(),
        lastCreatedAt: nextLastCreatedAt,
        paneLastCreatedAt: nextPaneLastCreatedAt,
      };
    } else {
      next = {
        ...existing,
        messages: [...existing.messages, message],
        cachedAt: Date.now(),
        lastCreatedAt: nextLastCreatedAt,
      };
    }
    const cache = new Map(state.sessionCache);
    cache.set(msgSessionId, next);
    return { sessionCache: cache };
  });
}

function reconcileOmpQuestion(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  message: Message,
) {
  const { sessionId, paneId, outputType: output } = message;
  if (!sessionId || paneId === undefined || !output || !("toolUseId" in output) || !output.toolUseId) return;
  const toolUseId = output.toolUseId;
  const input = output.type === "tool_use" && isOmpQuestionInput(output.input) ? output.input : undefined;
  const result = output.type === "tool_result" ? parseOmpQuestionResult(message.content) : undefined;
  if (!input && !result) return;
  const key = ompQuestionKey(sessionId, paneId, toolUseId);
  set((state) => {
    const previous = state.ompQuestions.get(key);
    const timestamp = message.timestamp.getTime();
    const dialogId = typeof input?.omp?.dialog_id === "string" ? input.omp.dialog_id : undefined;
    const reopened = !!dialogId && previous?.result?.status === "unavailable" &&
      timestamp >= (previous.updatedAt ?? 0);
    if (previous?.result && !reopened && (!result || (result.status === "unavailable" && previous.result.status !== "unavailable"))) return {};
    if ((input || result?.status === "unavailable") && previous?.updatedAt !== undefined && previous.updatedAt > timestamp) return {};
    const next: OmpQuestionState = result
      ? { sessionId, paneId, toolUseId, phase: result.status, result, updatedAt: message.timestamp.getTime() }
      : {
          ...(reopened ? {} : previous), sessionId, paneId, toolUseId,
          dialogId,
          phase: reopened ? "pending" : previous?.phase ?? "pending",
          updatedAt: timestamp,
        };
    const ompQuestions = new Map(state.ompQuestions);
    ompQuestions.set(key, next);
    saveOmpQuestionStates(ompQuestions);
    return { ompQuestions };
  });
}

/// Dispatch a message to either the current-session state (real-time
/// view) or the cached snapshot for another session (background tab),
/// and mark the session unread when it's a background tab so the
/// sidebar can show an activity dot.
function routeMessage(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState,
  message: Message,
  msgSessionId: string | undefined,
  rawPaneType: string | undefined,
  rawPaneId: number | string | undefined,
  serverCreatedAt?: string,
) {
  message = {
    ...message, sessionId: msgSessionId,
    paneId: normalizePaneId(rawPaneType, normalizeRawPaneId(rawPaneId)) ?? undefined,
    ...(serverCreatedAt ? { serverCreatedAt, timestamp: new Date(serverCreatedAt) } : {}),
  };
  reconcileOmpQuestion(set, message);
  const { sessionId: currentSessionId } = get();
  if (!msgSessionId || msgSessionId === currentSessionId) {
    addMessageWithPaneRouting(set, get, message, rawPaneType, rawPaneId);
    return;
  }
  appendToCachedSession(set, msgSessionId, message, rawPaneType, rawPaneId, serverCreatedAt);
  set((state) => {
    if (state.unreadSessions.has(msgSessionId)) return {};
    const next = new Set(state.unreadSessions);
    next.add(msgSessionId);
    return { unreadSessions: next };
  });
}

function addMessageWithPaneRouting(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState,
  message: Message,
  rawPaneType: string | undefined,
  rawPaneId: number | string | undefined
) {
  const paneId = normalizePaneId(rawPaneType, normalizeRawPaneId(rawPaneId));
  let { isDualPane } = get();

  // Auto-detect dual pane mode when we receive a pane identifier
  if (paneId && !isDualPane) {
    set({ isDualPane: true });
    isDualPane = true;
  }

  if (isDualPane && paneId) {
    const key = paneKey(paneId);
    set((state) => {
      const current = state.paneMessages[key] || [];
      const newPaneMessages = { ...state.paneMessages, [key]: mergeOmpQuestionMessages(current, message) };
      return {
        paneMessages: newPaneMessages,
        // Legacy compat
        deadloopMessages: newPaneMessages[paneKey(PANE_ID_DEADLOOP)] || state.deadloopMessages,
        interactiveMessages: newPaneMessages[paneKey(PANE_ID_INTERACTIVE)] || state.interactiveMessages,
      };
    });
  } else {
    set((state) => ({ messages: [...state.messages, message] }));
  }
}

/// After WS reconnect, ask the server for every stored message with
/// `created_at > <watermark>`. Sends nothing if we have no watermark yet —
/// first attach of the tab has nothing to catch up on, the regular
/// session_messages reply covers it.
///
/// Watermark preference: `reconnectWatermarks[sid]` (frozen at reconnect
/// time) > `sessionLastCreatedAt[sid]` (live). The frozen one matters when
/// a stream_message arrived after reconnect but before the user clicked
/// this tab — without it, the live watermark would skip past the
/// disconnect-window messages still sitting on disk.
const PENDING_SENDS_KEY = "apas_pending_sends";
const PENDING_ANSWERS_KEY = "apas_pending_answers";
const ANSWERED_QUESTIONS_KEY = "apas_answered_questions";
const PENDING_LABELS_KEY = "apas_pending_labels";

/// One unacked pane-label rename waiting for confirmation that the CLI
/// received it (the next PaneList shows the new label). Persisted so a
/// dropped WS frame doesn't silently revert the user's rename.
export interface PendingLabel {
  paneId: number;
  label: string;
  sessionId: string;
  createdAt: number;
  attempts: number;
}

function loadPendingLabels(): PendingLabel[] {
  if (typeof localStorage === "undefined") return [];
  try {
    const raw = localStorage.getItem(PENDING_LABELS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? (parsed as PendingLabel[]) : [];
  } catch {
    return [];
  }
}

function savePendingLabels(items: PendingLabel[]) {
  if (typeof localStorage === "undefined") return;
  try {
    if (items.length === 0) {
      localStorage.removeItem(PENDING_LABELS_KEY);
    } else {
      localStorage.setItem(PENDING_LABELS_KEY, JSON.stringify(items));
    }
  } catch {
    // best-effort
  }
}

/// One unacked AskUserQuestion answer waiting for confirmation that
/// claude actually processed it (the answered tool_result arrives).
/// Persisted so a page refresh doesn't drop the submission on the
/// floor — mako Claude-6 reproduced this exact symptom (user answered,
/// answer never reached claude, refresh → card asks again).
export interface PendingAnswer {
  toolUseId: string;
  answers: Record<string, string>;
  sessionId: string;
  createdAt: number;
  attempts: number;
}

function loadPendingAnswers(): PendingAnswer[] {
  if (typeof localStorage === "undefined") return [];
  try {
    const raw = localStorage.getItem(PENDING_ANSWERS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? (parsed as PendingAnswer[]) : [];
  } catch {
    return [];
  }
}

function savePendingAnswers(items: PendingAnswer[]) {
  if (typeof localStorage === "undefined") return;
  try {
    if (items.length === 0) {
      localStorage.removeItem(PENDING_ANSWERS_KEY);
    } else {
      localStorage.setItem(PENDING_ANSWERS_KEY, JSON.stringify(items));
    }
  } catch {
    // best-effort
  }
}

/// Recover the answers from the prose a provider records for an answered
/// question: `The user answered: "Which?"="This", "And?"="That"`.
///
/// Terminal panes have no structured echo — the transcript is the only record
/// — so this is what lets the card settle on what the agent actually took,
/// rather than on the option the human clicked.
export function parseRecordedAnswers(
  content: unknown,
): Record<string, string> | undefined {
  if (typeof content !== "string" || !content.includes("answered")) return undefined;
  const answers: Record<string, string> = {};
  const pair = /"((?:[^"\\]|\\.)*)"\s*=\s*"((?:[^"\\]|\\.)*)"/g;
  for (const match of content.matchAll(pair)) {
    const unescape = (s: string) => s.replace(/\\(["\\])/g, "$1");
    answers[unescape(match[1])] = unescape(match[2]);
  }
  return Object.keys(answers).length > 0 ? answers : undefined;
}

/// Persisted mirror of `answeredQuestions`. Restores the
/// AskUserQuestionCard's "submitted" state after a refresh so the
/// user isn't asked to re-answer a question they've already answered.
/// Keyed by tool_use_id → answers.
function loadAnsweredQuestions(): Map<string, Record<string, string>> {
  if (typeof localStorage === "undefined") return new Map();
  try {
    const raw = localStorage.getItem(ANSWERED_QUESTIONS_KEY);
    if (!raw) return new Map();
    const parsed = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object") return new Map();
    return new Map(Object.entries(parsed as Record<string, Record<string, string>>));
  } catch {
    return new Map();
  }
}

function saveAnsweredQuestions(m: Map<string, Record<string, string>>) {
  if (typeof localStorage === "undefined") return;
  try {
    if (m.size === 0) {
      localStorage.removeItem(ANSWERED_QUESTIONS_KEY);
    } else {
      const obj: Record<string, Record<string, string>> = {};
      for (const [k, v] of m) obj[k] = v;
      localStorage.setItem(ANSWERED_QUESTIONS_KEY, JSON.stringify(obj));
    }
  } catch {
    // best-effort
  }
}

function loadPendingSends(): PendingSend[] {
  if (typeof localStorage === "undefined") return [];
  try {
    const raw = localStorage.getItem(PENDING_SENDS_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) ? (parsed as PendingSend[]) : [];
  } catch {
    return [];
  }
}

function savePendingSends(items: PendingSend[]) {
  if (typeof localStorage === "undefined") return;
  try {
    if (items.length === 0) {
      localStorage.removeItem(PENDING_SENDS_KEY);
    } else {
      localStorage.setItem(PENDING_SENDS_KEY, JSON.stringify(items));
    }
  } catch {
    // quota / disabled storage — best-effort, in-memory state still works.
  }
}

/** Show a refusal on this page's own bubble for the send, keeping its text.
 *  The bubble keeps its `optimistic-` id, so an echo of an attempt that was
 *  delivered after all still claims it (and clears the refusal). */
function withRefusedSendBubble(
  state: AppState,
  sendId: string,
  paneId: number | null | undefined,
  error: string,
): Partial<AppState> {
  const bubbleId = `optimistic-${sendId}`;
  const keys = paneId == null
    ? Object.keys(state.paneMessages)
    : [paneKey(paneId), ...Object.keys(state.paneMessages)];
  for (const key of keys) {
    const bucket = state.paneMessages[key];
    const index = bucket ? bucket.findIndex((message) => message.id === bubbleId) : -1;
    if (!bucket || index < 0) continue;
    const updated = [...bucket];
    updated[index] = { ...updated[index], deliveryError: error };
    const paneMessages = { ...state.paneMessages, [key]: updated };
    return {
      paneMessages,
      // Legacy compat, as addMessageToPane keeps them.
      deadloopMessages: paneMessages[paneKey(PANE_ID_DEADLOOP)] || [],
      interactiveMessages: paneMessages[paneKey(PANE_ID_INTERACTIVE)] || [],
    };
  }
  return {};
}

/**
 * Settle typed input the server refused: a `mutation_ack` for `input`, whose
 * `request_id` is the send's `client_msg_id`. Its outcome is known, whichever
 * attempt (first send, retransmission or replay) the server answered:
 * - it leaves the pending queue, in memory and in storage, so it is neither
 *   retransmitted nor replayed after a reconnect: the server records only
 *   the ids of input it delivers, so once the tab's machine runs the project
 *   a resend would be delivered as new input, long after the user saw it
 *   refused;
 * - a terminal delivery stops waiting for the transcript and shows the
 *   server's reason, keeping its text to restore;
 * - this page's bubble for it shows the reason, keeping its text.
 * The `error` frame carrying the same reason has already raised the notice,
 * so nothing more is announced. An id this page is not tracking (settled
 * already, or never sent here) changes nothing.
 */
function settleRefusedInput(data: Record<string, unknown>, set: StoreSet, get: () => AppState) {
  const sendId = data.request_id;
  const sessionId = data.session_id;
  if (data.accepted !== false || typeof sendId !== "string" || !sendId || typeof sessionId !== "string") return;
  const { pendingSends, pendingTerminalDeliveries } = get();
  const send = pendingSends.find((entry) => entry.id === sendId && entry.sessionId === sessionId);
  const delivery = pendingTerminalDeliveries.find((entry) =>
    entry.id === sendId && entry.sessionId === sessionId && !entry.error);
  if (!send && !delivery) return;
  const error = typeof data.error === "string" && data.error.trim()
    ? data.error
    : "The server refused this message.";
  const paneId = typeof data.pane_id === "number" ? data.pane_id : send?.paneId ?? delivery?.paneId;
  set((state) => {
    const next: Partial<AppState> = state.sessionId === sessionId
      ? withRefusedSendBubble(state, sendId, paneId, error)
      : {};
    if (send) {
      next.pendingSends = state.pendingSends.filter((entry) => entry.id !== sendId);
      savePendingSends(next.pendingSends);
    }
    if (delivery) {
      next.pendingTerminalDeliveries = state.pendingTerminalDeliveries.map((entry) =>
        entry.id === sendId && entry.sessionId === sessionId ? { ...entry, error } : entry);
      saveTerminalDeliveries(next.pendingTerminalDeliveries);
    }
    return next;
  });
}

/// Retransmit any unacked pending sends for the current session. Called
/// after authenticate (and reconnect) so the server gets a second
/// chance at sends that landed in the void during a silently-stale WS.
/// Duplicate-arrival risk: if the server got the original send, the
/// retry's `user_input` echo will arrive and both copies will dedup
/// against the optimistic placeholder via content+recency match.
function flushPendingSends(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState,
) {
  const state = get();
  const ws = state.ws;
  const currentSid = state.sessionId;
  if (!ws || ws.readyState !== WebSocket.OPEN || !currentSid) return;
  const toFlush = state.pendingSends.filter((p) => p.sessionId === currentSid);
  if (toFlush.length === 0) return;
  const now = Date.now();
  // Drop entries older than 10 minutes; bump attempt counter on the rest.
  const next: PendingSend[] = state.pendingSends
    .filter((p) => p.sessionId !== currentSid || now - p.createdAt <= 10 * 60_000)
    .map((p) =>
      p.sessionId === currentSid ? { ...p, attempts: p.attempts + 1 } : p,
    );
  for (const entry of toFlush) {
    if (now - entry.createdAt > 10 * 60_000) continue;
    ws.send(
      JSON.stringify({
        type: "input",
        session_id: entry.sessionId,
        text: entry.text,
        pane_type: entry.paneType,
        pane_id: entry.paneId,
        client_msg_id: entry.id,
      }),
    );
  }
  savePendingSends(next);
  set({ pendingSends: next });
}

/// Retransmit any unacked AskUserQuestion answers for the current
/// session. Mirrors flushPendingSends. Called after authenticate so a
/// dropped answer eventually lands. Duplicate-arrival risk: if the
/// CLI got the original answer, it removed the pending_questions entry
/// and the retry logs a warn ("no matching pending AskUserQuestion")
/// and is dropped harmlessly.
function flushPendingAnswers(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState,
) {
  const state = get();
  const ws = state.ws;
  const currentSid = state.sessionId;
  if (!ws || ws.readyState !== WebSocket.OPEN || !currentSid) return;
  const toFlush = state.pendingAnswers.filter((p) => p.sessionId === currentSid && !p.toolUseId.startsWith("omp:"));
  if (toFlush.length === 0) return;
  // No TTL. An AskUserQuestion answer is unreconciled history: retransmit
  // it on every reconnect for as long as it's still pending, no matter how
  // old. The entry is cleared only when the server's message history shows
  // the question resolved — its tool_result arrives (answered OR cancelled;
  // see the tool_result handler that trims pendingAnswers). Dropping it on
  // a timer stranded the pane forever when the answer was lost or
  // misrouted. Idempotent: the CLI matches by tool_use_id, so a duplicate
  // no-ops if the answer already landed.
  const next: PendingAnswer[] = state.pendingAnswers.map((p) =>
    p.sessionId === currentSid ? { ...p, attempts: p.attempts + 1 } : p,
  );
  for (const entry of toFlush) {
    ws.send(
      JSON.stringify({
        type: "answer_question",
        // Carry the question's own session so a reconnect retry lands on
        // the right pane even if the connection's active session drifted.
        session_id: entry.sessionId,
        tool_use_id: entry.toolUseId,
        answers: entry.answers,
      }),
    );
  }
  savePendingAnswers(next);
  set({ pendingAnswers: next });
}

/// Retransmit any unacked pane-label renames for the current session.
/// Confirmed cleared when the incoming PaneList carries the matching
/// label for the pane_id.
function flushPendingLabels(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState,
) {
  const state = get();
  const ws = state.ws;
  const currentSid = state.sessionId;
  if (!ws || ws.readyState !== WebSocket.OPEN || !currentSid) return;
  const toFlush = state.pendingLabels.filter((p) => p.sessionId === currentSid);
  if (toFlush.length === 0) return;
  const now = Date.now();
  const next: PendingLabel[] = state.pendingLabels
    .filter((p) => p.sessionId !== currentSid || now - p.createdAt <= 60 * 60_000)
    .map((p) =>
      p.sessionId === currentSid ? { ...p, attempts: p.attempts + 1 } : p,
    );
  for (const entry of toFlush) {
    if (now - entry.createdAt > 60 * 60_000) continue;
    ws.send(
      JSON.stringify({
        type: "update_pane_label",
        session_id: currentSid,
        pane_id: entry.paneId,
        label: entry.label,
      }),
    );
  }
  savePendingLabels(next);
  set({ pendingLabels: next });
}

/// Convert a session's in-memory per-pane watermark map (paneId → server
/// `created_at`) into a plain Record for structured-clone persistence in
/// the session snapshot. Skips the synthetic `-1` legacy single-pane key.
/// Returns undefined when there's nothing worth persisting so the snapshot
/// field stays absent rather than `{}`.
export function paneWatermarksToRecord(
  m: Map<number, string> | undefined,
): Record<string, string> | undefined {
  if (!m || m.size === 0) return undefined;
  const rec: Record<string, string> = {};
  for (const [pid, ts] of m) {
    if (pid < 0) continue;
    rec[String(pid)] = ts;
  }
  return Object.keys(rec).length > 0 ? rec : undefined;
}

/// Update the per-pane watermark for `(sessionId, paneId)` and
/// recompute the session-level watermark as the MIN across all known
/// panes. Caller passes `paneId = null` for messages that aren't
/// pane-scoped (legacy single-pane mode) — those advance the session
/// watermark directly under a synthetic "null" key. The MIN-semantics
/// guarantees a `after_created_at = sessionLastCreatedAt[sid]`
/// catchup query returns ALL missed messages for every pane, not
/// just the fast ones.
function bumpWatermark(
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  sessionId: string,
  paneId: number | null,
  serverCreatedAt: string,
) {
  set((state) => {
    const sessionMap = state.paneLastCreatedAt.get(sessionId) ?? new Map<number, string>();
    const key = paneId ?? -1; // -1 = legacy single-pane bucket
    const prev = sessionMap.get(key);
    if (prev && prev >= serverCreatedAt) return {};
    const nextSession = new Map(sessionMap);
    nextSession.set(key, serverCreatedAt);
    const nextOuter = new Map(state.paneLastCreatedAt);
    nextOuter.set(sessionId, nextSession);
    // Recompute the session watermark as the MIN of per-pane maxes.
    // A pane we haven't seen any message from has no entry, so it
    // doesn't constrain the min. Once it sends its first message
    // we'll start tracking it; until then a catchup that uses the
    // current min is still safe for it (it asks for everything since
    // a time we know we've already seen for some pane).
    let minTs: string | undefined;
    for (const v of nextSession.values()) {
      if (!minTs || v < minTs) minTs = v;
    }
    const nextLast = new Map(state.sessionLastCreatedAt);
    if (minTs) nextLast.set(sessionId, minTs);
    return {
      paneLastCreatedAt: nextOuter,
      sessionLastCreatedAt: nextLast,
    };
  });
}

function requestCatchupIfNeeded(get: () => AppState, sessionId: string) {
  const state = get();
  const ws = state.ws;
  if (!ws || ws.readyState !== WebSocket.OPEN) return;
  // Per-pane watermarks are the preferred shape — they let the
  // server return only the messages each pane actually missed, no
  // overfetch. Build a {pane_id: ts} object from paneLastCreatedAt
  // (skipping the synthetic -1 sentinel for legacy single-pane).
  const paneMap = state.paneLastCreatedAt.get(sessionId);
  if (paneMap && paneMap.size > 0) {
    const wm: Record<string, string> = {};
    for (const [pid, ts] of paneMap) {
      if (pid < 0) continue;
      wm[String(pid)] = ts;
    }
    if (Object.keys(wm).length > 0) {
      ws.send(
        JSON.stringify({
          type: "get_session_messages",
          session_id: sessionId,
          pane_watermarks: wm,
        }),
      );
      return;
    }
  }
  // Fall back to the single-cutoff form when we have no per-pane
  // history yet (e.g. fresh tab, only the session-level mark survived
  // via an IDB snapshot). Server still handles `after_created_at`.
  const after =
    state.reconnectWatermarks.get(sessionId) ??
    state.sessionLastCreatedAt.get(sessionId);
  if (!after) return;
  ws.send(
    JSON.stringify({
      type: "get_session_messages",
      session_id: sessionId,
      after_created_at: after,
    }),
  );
}

/** Exported for tests: lets a spec drive a single server frame through
 *  the dispatch without standing up a WebSocket. */
function decodeTerminalLifecycle(value: unknown): TerminalLifecycle {
  return value === "running" ||
    value === "disconnected" ||
    value === "exited" ||
    value === "unknown"
    ? value
    : "unknown";
}

function decodePaneWorkSummary(value: unknown): PaneWorkSummary | null {
  if (!value || typeof value !== "object") return null;
  const record = value as Record<string, unknown>;
  if (
    typeof record.session_id !== "string" ||
    typeof record.pane_id !== "number" ||
    typeof record.window_start !== "string" ||
    typeof record.window_end !== "string" ||
    typeof record.status !== "string"
  ) {
    return null;
  }
  return {
    protocolVersion: typeof record.protocol_version === "number" ? record.protocol_version : 1,
    sessionId: record.session_id,
    paneId: record.pane_id,
    windowStart: record.window_start,
    windowEnd: record.window_end,
    windowKind: record.window_kind === "current" ? "current" : "completed",
    status: record.status as PaneWorkSummaryStatus,
    summary: typeof record.summary === "string" ? record.summary : undefined,
    sourceDigest: typeof record.source_digest === "string" ? record.source_digest : "",
    sourceMessageCount: typeof record.source_message_count === "number" ? record.source_message_count : 0,
    sourceThrough: typeof record.source_through === "string" ? record.source_through : undefined,
    generatedAt: typeof record.generated_at === "string" ? record.generated_at : undefined,
    updatedAt: typeof record.updated_at === "string" ? record.updated_at : undefined,
    provider: typeof record.provider === "string" ? record.provider : undefined,
    model: typeof record.model === "string" ? record.model : undefined,
    attempts: typeof record.attempts === "number" ? record.attempts : 0,
    error: typeof record.error === "string" ? record.error : undefined,
  };
}

function parseCliLifecycleInventory(raw: unknown): CliLifecycleInventory {
  const value = raw && typeof raw === "object"
    ? raw as Record<string, unknown>
    : {};
  const panes = Array.isArray(value.panes)
    ? value.panes.flatMap((item) => {
        if (!item || typeof item !== "object") return [];
        const pane = item as Record<string, unknown>;
        const mode = pane.mode;
        if (typeof pane.pane_id !== "number" || ![
          "live_adoptable",
          "restart_required_on_cli_reboot",
          "structured_pane_may_resume",
        ].includes(String(mode))) return [];
        return [{
          pane_id: pane.pane_id,
          mode: mode as PanePreservationMode,
          runtime_id: typeof pane.runtime_id === "string" ? pane.runtime_id : undefined,
        }];
      })
    : [];
  return {
    persistent_terminal_hosting: value.persistent_terminal_hosting === true,
    panes,
  };
}

export function handleServerMessage(
  data: Record<string, unknown>,
  set: (partial: Partial<AppState> | ((state: AppState) => Partial<AppState>)) => void,
  get: () => AppState
) {
  switch (data.type) {
    case "mutation_ack": {
      if (data.mutation === "input") {
        settleRefusedInput(data, set, get);
        break;
      }
      if (data.mutation !== "question" || typeof data.request_id !== "string") break;
      set((state) => {
        const entry = [...state.ompQuestions].find(([, question]) =>
          question.requestId === data.request_id && question.sessionId === data.session_id &&
          question.paneId === data.pane_id);
        if (!entry || entry[1].result) return {};
        const [key, question] = entry;
        const ompQuestions = new Map(state.ompQuestions);
        ompQuestions.set(key, {
          ...question,
          phase: data.accepted === true ? "accepted" : data.question_pending === true ? "pending" : "uncertain",
          error: typeof data.error === "string" ? data.error : undefined,
        });
        saveOmpQuestionStates(ompQuestions);
        return { ompQuestions };
      });
      break;
    }
    case "authenticated":
      // The server sends this connection the views it may have: one left from
      // the last connection may be of a machine whose access has ended since,
      // which nothing would say. Another account starts with nothing.
      set((state) => state.userId === data.user_id
        ? { codexInstances: {} }
        : withoutCodexInstances(state));
      set({
        connected: true,
        isAuthenticated: true,
        userId: data.user_id as string,
        userEmail: (data.user_email as string | undefined) ?? get().userEmail,
        accountStatus:
          (data.account_status as "active" | "suspended" | undefined) ?? null,
        serverVersion: (data.server_version as string | undefined) ?? null,
        negotiatedCapabilities: new Set(
          Array.isArray(data.negotiated_capabilities)
            ? (data.negotiated_capabilities as string[])
            : [],
        ),
      });
      if (data.user_email) {
        localStorage.setItem("apas_user_email", data.user_email as string);
      }
      if (data.account_status) {
        localStorage.setItem("apas_account_status", data.account_status as string);
      }
      // Answers to launches sent on an earlier socket can never arrive on this
      // one; its close normally reported them already.
      markAddPaneRequestsUnconfirmed(set, get, (_request, sentOn) =>
        sentOn === undefined || sentOn < wsGeneration);
      storeDebugLog("Authenticated as user:", data.user_id);
      get().refreshCliClients();
      get().listMachines();
      get().listSessions();
      get().startAutoRefresh();
      // Freeze the current live watermarks before any post-reconnect
      // stream_message can advance them. Catchup queries that fire later
      // (either via the fan-out below or via a user click into a cached
      // tab) use these frozen values so disconnect-window messages on
      // disk aren't silently skipped over.
      set((state) => ({
        reconnectWatermarks: new Map(state.sessionLastCreatedAt),
      }));
      {
        // Prefer the in-memory sessionId (what this tab is currently viewing)
        // over localStorage — otherwise a reconnect could hijack this tab to a
        // session another browser tab wrote to localStorage.
        const pendingAttachment = get().pendingSessionAttachment;
        const currentSessionId = get().sessionId;
        const sessionToRestore =
          pendingAttachment?.sessionId ||
          currentSessionId ||
          localStorage.getItem("apas_session_id");
        if (sessionToRestore) {
          // Request the current (or still-pending) project first. The active
          // view and localStorage remain unchanged until the server confirms
          // this exact session, which prevents a denied/stale project from
          // flashing cached content during reconnect.
          storeDebugLog("Restoring session:", sessionToRestore);
          get().attachSession(
            sessionToRestore,
            pendingAttachment?.forceReload ?? false,
          );
          setTimeout(() => {
            // Retry only while the same request is unresolved. This preserves
            // the old fast reconnect behavior without allowing a late retry
            // to supersede a newer user selection.
            const pending = get().pendingSessionAttachment;
            const wsNow = get().ws;
            if (
              pending?.sessionId === sessionToRestore &&
              wsNow &&
              wsNow.readyState === WebSocket.OPEN
            ) {
              wsNow.send(JSON.stringify({
                type: "attach_session",
                session_id: sessionToRestore,
              }));
            }
          }, 500);
        }
        // Subscribe to every other session we have a cached snapshot for
        // so the server starts pushing stream_messages for them too. This
        // is what makes background tabs stay live without the user having
        // to click into them. AttachSession is multi-attach on the server
        // since the previous commit — earlier attachments aren't dropped.
        //
        // DO NOT fire requestCatchupIfNeeded here. Each catchup is a full
        // jsonl scan on the server; fanning out across 12 cached sessions
        // on every reconnect (and now on every hard refresh, since the
        // IDB-seeded watermarks made the early-return path inert) was the
        // OOM trigger. Click-time catchup in attachSession uses the
        // frozen `reconnectWatermarks` snapshot so it still fetches the
        // disconnect-window gap correctly — at the cost of background
        // tabs being momentarily stale until the user opens them.
        //
        // Stagger the attach sends anyway so 12 simultaneous attaches
        // don't pile up on the server's per-connection mpsc queue.
        const ws = get().ws;
        const cachedIds = Array.from(get().sessionCache.keys());
        cachedIds
          .filter((sid) => sid !== sessionToRestore)
          .forEach((sid, idx) => {
            setTimeout(() => {
              if (ws && ws.readyState === WebSocket.OPEN) {
                ws.send(JSON.stringify({ type: "attach_session", session_id: sid }));
              }
            }, 800 + idx * 150);
          });
      }
      break;

    case "cli_lifecycle_inventory": {
      const lifecycleSessionId = data.session_id as string | undefined;
      if (!lifecycleSessionId) break;
      const inventory = parseCliLifecycleInventory(data.inventory);
      // One per instance: a per-session inventory would flip to whichever
      // machine reported last.
      const machineKey = lifecycleMachineKey(
        typeof data.machine_id === "string" ? data.machine_id : undefined,
      );
      set((state) => ({
        cliLifecycleInventories: {
          ...state.cliLifecycleInventories,
          [lifecycleSessionId]: {
            ...state.cliLifecycleInventories[lifecycleSessionId],
            [machineKey]: inventory,
          },
        },
      }));
      break;
    }

    case "cli_lifecycle_status": {
      const lifecycleSessionId = data.session_id as string | undefined;
      const requestId = data.request_id as string | undefined;
      const operation = data.operation as CliLifecycleOperation | undefined;
      const phase = data.phase as CliLifecyclePhase | undefined;
      if (!lifecycleSessionId || !requestId || !operation || !phase) break;
      const prior = get().cliLifecycleOperations[requestId];
      const inventory = data.inventory == null
        ? prior?.inventory
        : parseCliLifecycleInventory(data.inventory);
      const lifecycleMachineId = typeof data.machine_id === "string" && data.machine_id
        ? data.machine_id
        : prior?.machineId;
      const next: CliLifecycleStatus = {
        sessionId: lifecycleSessionId,
        requestId,
        machineId: lifecycleMachineId,
        operation,
        phase,
        message: typeof data.message === "string" ? data.message : undefined,
        inventory,
        startedAt: prior?.startedAt ?? Date.now(),
        updatedAt: Date.now(),
      };
      set((state) => ({
        cliLifecycleOperations: {
          ...state.cliLifecycleOperations,
          [requestId]: next,
        },
        cliLifecycleLatestBySession: {
          ...state.cliLifecycleLatestBySession,
          [lifecycleSessionId]: requestId,
        },
        // A carried inventory replaces only the machine the request was for.
        ...(inventory ? {
          cliLifecycleInventories: {
            ...state.cliLifecycleInventories,
            [lifecycleSessionId]: {
              ...state.cliLifecycleInventories[lifecycleSessionId],
              [lifecycleMachineKey(lifecycleMachineId)]: inventory,
            },
          },
        } : {}),
      }));
      if (phase === "succeeded") {
        get().showToast(
          "CLI reboot completed",
          "success",
        );
      } else if (phase === "failed" || phase === "timed_out") {
        get().showToast(
          next.message ?? "CLI lifecycle operation failed",
          "error",
        );
      }
      break;
    }

    case "authentication_failed":
      console.error("Authentication failed:", data.reason);
      localStorage.removeItem("apas_token");
      localStorage.removeItem("apas_user_id");
      localStorage.removeItem("apas_user_email");
      localStorage.removeItem("apas_account_status");
      set({
        connected: false,
        isAuthenticated: false,
        token: null,
        userId: null,
        userEmail: null,
        accountStatus: null,
        serverVersion: null,
        ...withoutCodexInstances(get()),
      });
      break;

    case "cli_clients": {
      const clients = (data.clients as Array<Record<string, unknown>>) || [];
      const parsedClients = clients.map((c) => ({
        id: c.id as string,
        name: c.name as string | undefined,
        status: (c.status as "online" | "offline" | "busy") || "offline",
        version: c.version as string | undefined,
        lastSeen: c.last_seen as string | undefined,
        activeSession: c.active_session as string | undefined,
      }));

      const { sessionId } = get();
      const hasActiveClientInOurList = sessionId
        ? parsedClients.some(c => c.activeSession === sessionId)
        : false;

      set((state) => {
        const next: Partial<AppState> = {
          cliClients: parsedClients,
          ...(hasActiveClientInOurList ? { isAttached: true } : {}),
        };

        // Every instance of a project on several machines reports its
        // session; another machine attaching or leaving must not re-key this
        // view's layout to whichever of them is listed first.
        const activeClientIdForSession = sessionId
          ? liveSessionCliClientId(
              parsedClients,
              sessionId,
              state.sessions.find((session) => session.id === sessionId)?.cliClientId,
              state.cliClientId,
            )
          : undefined;
        if (activeClientIdForSession && state.cliClientId !== activeClientIdForSession) {
          next.cliClientId = activeClientIdForSession;
          if (typeof window !== "undefined") {
            localStorage.setItem("apas_cli_client_id", activeClientIdForSession);
          }
        }

        return next;
      });
      break;
    }

    case "machines": {
      const machines = (data.machines as Array<Record<string, unknown>>) || [];
      const parsed: MachineWithProjects[] = machines.map((item) => {
        const machine = (item.machine as Record<string, unknown>) || {};
        const projects = (item.projects as Array<Record<string, unknown>>) || [];
        return {
          machine: {
            machineId: machine.machine_id as string,
            hostname: machine.hostname as string,
            os: machine.os as string,
            arch: machine.arch as string,
            daemonVersion: machine.daemon_version as string | undefined,
            deepseekBackend: machine.deepseek_backend
              ? {
                  // The server still sends the owner the key itself. It is
                  // deliberately not read: nothing here shows it.
                  apiBaseUrl: ((machine.deepseek_backend as Record<string, unknown>).api_base_url as string | undefined),
                  apiKeyConfigured: Boolean(
                    (machine.deepseek_backend as Record<string, unknown>).api_key_configured
                  ),
                }
              : undefined,
            lastSeen: machine.last_seen as string | undefined,
            providers: parseMachineProviders(machine.providers),
          },
          projects: projects.map((project) => ({
            projectId: project.project_id as string,
            name: project.name as string | undefined,
            path: project.path as string,
            isRunning: Boolean(project.is_running),
            preferredMachineId: project.preferred_machine_id as string | undefined,
            pid: project.pid as number | undefined,
            memoryKb: project.memory_kb as number | undefined,
            lastError: project.last_error as string | undefined,
            gitRemote: typeof project.git_remote === "string" && project.git_remote
              ? project.git_remote
              : undefined,
            openState: parseOpenState(project.open_state),
            part: parseMachinePart(project.part),
            partReason: typeof project.part_reason === "string" && project.part_reason
              ? project.part_reason
              : undefined,
            otherHosts: parseProjectHosts(project.other_hosts),
          })),
          clusterOwnerUserId: item.cluster_owner_user_id as string | undefined,
          clusterAccess: (item.cluster_access as "owner" | "member" | undefined) || "owner",
          sharedProvisioningAvailable: Boolean(item.shared_provisioning_available),
          localProjectRegistrationAvailable: Boolean(item.local_project_registration_available),
          // Older servers send neither; both then read as unavailable.
          daemonConnected: item.daemon_connected === true,
          projectInstancesAvailable: item.project_instances_available === true,
        };
      });

      set({ machines: parsed, machineListReceived: true });
      break;
    }

    case "session_started": {
      const newSessionId = data.session_id as string;
      const { sessionId: existing, pendingSessionAttachment } = get();
      if (pendingSessionAttachment) {
        // AttachSession success is a two-frame sequence. SessionStarted is
        // intentionally not the navigation commit: only the following,
        // correlated SessionAttached proves that authorization succeeded.
        storeDebugLog(
          "Deferring session_started until attachment confirmation:",
          newSessionId,
        );
        break;
      }
      // Only adopt the session if we don't already have one — otherwise this
      // is a newly-created session or a stale response for an old request.
      if (!existing || existing === newSessionId) {
        set({ sessionId: newSessionId });
        storeDebugLog("Session started:", newSessionId);
      } else {
        storeDebugLog(
          "Ignoring stale session_started for",
          newSessionId,
          "(currently on",
          existing,
          ")",
        );
      }
      break;
    }

    case "session_status":
      storeDebugLog("Session status:", data.status);
      break;

    case "session_attached": {
      const hasActiveCli = data.has_active_cli as boolean;
      const attachedSessionId = data.session_id as string | undefined;
      storeDebugLog("Session attached, has active CLI:", hasActiveCli, attachedSessionId);
      const pending = get().pendingSessionAttachment;
      if (attachedSessionId && pending?.sessionId === attachedSessionId) {
        set({ pendingSessionAttachment: null });
        get().commitSessionAttachment(
          attachedSessionId,
          hasActiveCli,
          pending.forceReload,
        );
        // Mutations queued through a disconnected transport are safe to replay
        // only after the server has re-authorized and attached this session.
        flushPendingSends(set, get);
        flushPendingAnswers(set, get);
        flushPendingLabels(set, get);
      }
      const currentSessionId = get().sessionId;
      // Reconnect subscribes this socket to cached background sessions too.
      // Their confirmations can arrive after the current project's reply, so
      // never let a background (often inactive) session disable the current
      // project's composer. Older servers omitted session_id, hence the
      // compatibility fallback.
      set((state) => {
        const workingPanesBySession = new Map(state.workingPanesBySession);
        if (attachedSessionId && !hasActiveCli) workingPanesBySession.delete(attachedSessionId);
        return {
          ...(attachedSessionId && {
            sessions: state.sessions.map((session) => session.id === attachedSessionId
              ? { ...session, isActive: hasActiveCli, isWorking: hasActiveCli && Boolean(session.isWorking) }
              : session),
          }),
          ...(!attachedSessionId || attachedSessionId === currentSessionId
            ? { isAttached: hasActiveCli }
            : {}),
          workingPanesBySession,
        };
      });
      break;
    }

    case "session_attachment_rejected": {
      const rejectedSessionId = data.session_id as string | undefined;
      if (!rejectedSessionId) break;
      const pending = get().pendingSessionAttachment;
      // A rejection can arrive after the user selected another project, or
      // from a background cache subscription. It must not roll back or toast
      // over the newer foreground intent.
      if (pending?.sessionId !== rejectedSessionId) {
        storeDebugLog("Ignoring stale/background attachment rejection:", rejectedSessionId);
        break;
      }
      const reason = data.reason as string | undefined;
      const activeSessionWasRejected = get().sessionId === rejectedSessionId;
      set((state) => ({
        pendingSessionAttachment: null,
        ...(activeSessionWasRejected ? { isAttached: false } : {}),
        ...(state.pendingPaneSelection?.sessionId === rejectedSessionId
          ? { pendingPaneSelection: null }
          : {}),
      }));
      // A reconnect can be the first authoritative signal that previously
      // cached project access was revoked. In that case there is no confirmed
      // workspace to retain: purge it just as project_access_changed does.
      if (activeSessionWasRejected && reason === "project_access_required") {
        const rejectedProject = get().sessions.find(
          (session) => session.id === rejectedSessionId,
        );
        if (rejectedProject) {
          get().forgetProject(rejectedProject.projectId ?? rejectedProject.id);
        } else {
          localStorage.removeItem("apas_session_id");
          localStorage.removeItem("apas_cli_client_id");
          void deleteSnapshotIdb(rejectedSessionId);
          set((state) => {
            const sessionCache = new Map(state.sessionCache);
            sessionCache.delete(rejectedSessionId);
            const sessionInstances = { ...state.sessionInstances };
            delete sessionInstances[rejectedSessionId];
            return {
              sessionInstances,
              addPaneRequests: withoutAddPaneRequests(
                state.addPaneRequests,
                (request) => request.sessionId === rejectedSessionId,
              ),
              ...withoutAutopilotOfSessions(state, new Set([rejectedSessionId])),
              sessionId: null,
              cliClientId: null,
              isAttached: false,
              messages: [],
              paneMessages: {},
              paneHasMore: {},
              paneStatuses: {},
              paneModes: {},
              pausedPanes: [],
              paneConfigs: [],
              paneListReceived: false,
              teamRecords: [],
              deadloopMessages: [],
              interactiveMessages: [],
              isDualPane: false,
              isDeadloopPaused: false,
              interactiveStatus: null,
              deadloopStatus: null,
              sessionCache,
            };
          });
        }
      }
      const fallback = reason === "host_machine_access_required"
        ? "This project is shared with you, but access to its hosting machine is required."
        : reason === "project_access_required"
          ? "You do not have access to this project."
          : reason === "session_not_found"
            ? "Project session not found."
            : "Project is unavailable.";
      get().showToast(
        typeof data.message === "string" && data.message.trim()
          ? data.message
          : fallback,
        "error",
      );
      break;
    }

    case "session_instances": {
      const instancesSessionId = data.session_id as string | undefined;
      const instances = parseSessionInstances(data.instances);
      if (!instancesSessionId || !instances) break;
      set((state) => {
        // An instance that left can no longer be rebooted through its old
        // inventory; one that comes back publishes a fresh one.
        let cliLifecycleInventories = state.cliLifecycleInventories;
        const inventories = state.cliLifecycleInventories[instancesSessionId];
        if (inventories) {
          const attachedKeys = new Set(
            instances.map((instance) => lifecycleMachineKey(instance.machineId)),
          );
          const kept = Object.fromEntries(
            Object.entries(inventories).filter(([key]) => attachedKeys.has(key)),
          );
          if (Object.keys(kept).length !== Object.keys(inventories).length) {
            cliLifecycleInventories = {
              ...state.cliLifecycleInventories,
              [instancesSessionId]: kept,
            };
          }
        }
        return {
          sessionInstances: { ...state.sessionInstances, [instancesSessionId]: instances },
          // The list entry carries whichever of the polled list and this push
          // arrived last, so readers of `SessionInfo.instances` stay current.
          sessions: state.sessions.some((session) => session.id === instancesSessionId)
            ? state.sessions.map((session) => session.id === instancesSessionId
              ? { ...session, instances }
              : session)
            : state.sessions,
          cliLifecycleInventories,
        };
      });
      break;
    }

    case "project_open_state": {
      // Only a server that negotiated the capability sends it.
      if (!get().negotiatedCapabilities.has(PROJECT_OPEN_STATE_CAPABILITY)) break;
      const report = parseProjectOpenStateFrame(data);
      if (!report) break;
      set((state) => ({
        projectOpenStates: { ...state.projectOpenStates, [report.projectId]: report },
        // The list entry carries whichever of the polled list and this push
        // arrived last, so the project lists show the new state at once.
        sessions: state.sessions.some((session) =>
          (session.projectId ?? session.id) === report.projectId && session.openState !== report.state)
          ? state.sessions.map((session) =>
            (session.projectId ?? session.id) === report.projectId
              ? { ...session, openState: report.state }
              : session)
          : state.sessions,
        machines: state.machines.some((entry) => entry.projects.some((project) =>
          project.projectId === report.projectId && project.openState !== report.state))
          ? state.machines.map((entry) => ({
            ...entry,
            projects: entry.projects.map((project) => project.projectId === report.projectId
              ? { ...project, openState: report.state }
              : project),
          }))
          : state.machines,
      }));
      break;
    }

    case "add_pane_result":
      applyAddPaneResult(data, set, get);
      break;

    case "pane_autopilot_receipt":
      applyAutopilotReceipt(data, set, get);
      break;

    case "autopilot_prompts_receipt":
      applyAutopilotPromptsReceipt(data, set, get);
      break;

    case "project_autopilot_prompts": {
      // The server sends it only to a viewer that negotiated saved prompts;
      // anything else is not this page's to show.
      if (!get().negotiatedCapabilities.has(PROJECT_AUTOPILOT_PROMPTS_CAPABILITY)) break;
      const reported = parseProjectAutopilotPromptsFrame(data);
      if (!reported) break;
      // Each frame is the whole list: it replaces what was held.
      set((state) => ({
        projectAutopilotPrompts: { ...state.projectAutopilotPrompts, [reported.sessionId]: reported.list },
      }));
      break;
    }

    case "codex_instances": {
      // The server sends it only to a viewer that negotiated Codex instances.
      if (!get().negotiatedCapabilities.has(CODEX_INSTANCES_CAPABILITY)) break;
      const reported = parseCodexInstancesFrame(data);
      if (!reported) break;
      const { machineId, entry } = reported;
      codexInstancesRevision += 1;
      const revision = codexInstancesRevision;
      // Each frame is the whole view: nothing of the last one survives it.
      set((state) => ({
        codexInstances: {
          ...state.codexInstances,
          [machineId]: entry.accessible ? { ...entry, revision } : entry,
        },
      }));
      break;
    }

    case "codex_instance_receipt":
      applyCodexInstanceReceipt(data, set, get);
      break;

    case "pane_autopilot_state": {
      const reported = parsePaneAutopilotFrame(data);
      if (!reported) break;
      const { sessionId: reportedSessionId, paneId: reportedPaneId, entry } = reported;
      const summary = autopilotSummaryFromState(entry.support, entry.state);
      set((state) => ({
        paneAutopilot: {
          ...state.paneAutopilot,
          [paneAutopilotKey(reportedSessionId, reportedPaneId)]: entry,
        },
        // The tab has reported since these were accepted, so what they did
        // is on screen.
        autopilotRequests: withoutAutopilotRequests(state.autopilotRequests, (request) =>
          request.status === "accepted"
            && request.sessionId === reportedSessionId
            && request.paneId === reportedPaneId),
        // Lists read the session entry's block; keep it current between two
        // polls of the session list, as `pane_status` does for activity. A
        // report that changes nothing a list shows leaves the list alone.
        ...(state.sessions.some((session) => session.id === reportedSessionId
          && session.panes?.some((pane) => pane.pane_id === reportedPaneId
            && JSON.stringify(pane.autopilot ?? null) !== JSON.stringify(summary)))
          ? {
              sessions: state.sessions.map((session) => session.id === reportedSessionId && session.panes
                ? {
                    ...session,
                    panes: session.panes.map((pane) => pane.pane_id === reportedPaneId
                      ? { ...pane, autopilot: summary }
                      : pane),
                  }
                : session),
            }
          : {}),
      }));
      break;
    }

    case "plan_review_request": {
      const paneId = data.pane_id as number | undefined;
      const toolUseId = data.tool_use_id as string | undefined;
      const toolName = data.tool_name as string | undefined;
      if (typeof paneId === "number" && typeof toolUseId === "string" && typeof toolName === "string") {
        set((state) => ({
          planReviewPending: [
            ...state.planReviewPending.filter((p) => p.toolUseId !== toolUseId),
            {
              paneId,
              toolUseId,
              toolName,
              input: data.input,
              arrivedAt: Date.now(),
            },
          ],
        }));
      }
      break;
    }

    // Terminal frames bypass the store entirely — see terminalBus. Putting
    // them in zustand would re-render every subscriber on each pty chunk.
    case "terminal_output": {
      const paneId = data.pane_id as number | undefined;
      const b64 = data.data_b64 as string | undefined;
      if (typeof paneId === "number" && typeof b64 === "string") {
        emitTerminal(paneId, {
          kind: "output",
          bytes: decodeBase64(b64),
          seq: (data.seq as number) ?? 0,
          instanceId: typeof data.instance_id === "string" ? data.instance_id : undefined,
        });
      }
      break;
    }

    case "terminal_snapshot": {
      const paneId = data.pane_id as number | undefined;
      const b64 = data.data_b64 as string | undefined;
      if (typeof paneId === "number" && typeof b64 === "string") {
        emitTerminal(paneId, {
          kind: "snapshot",
          bytes: decodeBase64(b64),
          seq: (data.seq as number) ?? 0,
          truncated: Boolean(data.truncated),
          instanceId: typeof data.instance_id === "string" ? data.instance_id : undefined,
          lifecycle: decodeTerminalLifecycle(data.lifecycle),
          status: typeof data.status === "string" ? data.status : undefined,
        });
      }
      break;
    }

    case "terminal_exited": {
      const paneId = data.pane_id as number | undefined;
      if (typeof paneId === "number") {
        emitTerminal(paneId, {
          kind: "exited",
          instanceId: typeof data.instance_id === "string" ? data.instance_id : undefined,
          status: typeof data.status === "string" ? data.status : undefined,
        });
      }
      break;
    }

    case "terminal_state": {
      const paneId = data.pane_id as number | undefined;
      if (typeof paneId === "number") {
        emitTerminal(paneId, {
          kind: "state",
          instanceId: typeof data.instance_id === "string" ? data.instance_id : undefined,
          lifecycle: decodeTerminalLifecycle(data.lifecycle),
          status: typeof data.status === "string" ? data.status : undefined,
        });
      }
      break;
    }

    case "pane_work_summaries": {
      const sessionId = data.session_id as string | undefined;
      const paneId = data.pane_id as number | undefined;
      if (sessionId && typeof paneId === "number") {
        const key = paneWorkSummaryKey(sessionId, paneId);
        const summaries = Array.isArray(data.summaries)
          ? data.summaries.map(decodePaneWorkSummary).filter((item): item is PaneWorkSummary => item !== null)
          : [];
        summaries.sort((left, right) => right.windowStart.localeCompare(left.windowStart));
        set((state) => ({
          paneWorkSummaries: {
            ...state.paneWorkSummaries,
            [key]: {
              summaries,
              availability: (data.availability as PaneWorkSummaryAvailability | undefined) ?? "unknown",
              loading: false,
              requestedAt: state.paneWorkSummaries[key]?.requestedAt,
            },
          },
        }));
      }
      break;
    }

    case "pane_work_summary_updated": {
      const sessionId = data.session_id as string | undefined;
      const paneId = data.pane_id as number | undefined;
      const summary = decodePaneWorkSummary(data.summary);
      if (sessionId && typeof paneId === "number" && summary) {
        const key = paneWorkSummaryKey(sessionId, paneId);
        set((state) => {
          const existing = state.paneWorkSummaries[key];
          const summaries = [...(existing?.summaries ?? [])];
          const index = summaries.findIndex(
            (item) => item.windowStart === summary.windowStart,
          );
          if (index >= 0) summaries[index] = summary;
          else summaries.push(summary);
          summaries.sort((left, right) => right.windowStart.localeCompare(left.windowStart));
          return {
            paneWorkSummaries: {
              ...state.paneWorkSummaries,
              [key]: {
                summaries,
                availability: (data.availability as PaneWorkSummaryAvailability | undefined)
                  ?? existing?.availability
                  ?? "unknown",
                loading: false,
                requestedAt: existing?.requestedAt,
              },
            },
          };
        });
      }
      break;
    }

    case "pane_diff": {
      const paneId = data.pane_id as number | undefined;
      if (typeof paneId === "number") {
        set((state) => ({
          paneDiffs: {
            ...state.paneDiffs,
            [paneId]: {
              branch: data.branch as string | undefined,
              base: data.base as string | undefined,
              diff: data.diff as string | undefined,
              error: data.error as string | undefined,
              fetchedAt: Date.now(),
            },
          },
        }));
      }
      break;
    }

    case "project_usage_stats": {
      const sessionId = data.session_id as string | undefined;
      const stats = data.stats as ProjectUsageStats | undefined;
      if (sessionId && stats) {
        set((state) => ({
          usageStats: { ...state.usageStats, [sessionId]: stats },
        }));
      }
      break;
    }

    case "project_flags_changed": {
      const sessionId = data.session_id as string | undefined;
      const autoApproveTodos = data.auto_approve_todos === true;
      const autoMergePrs = data.auto_merge_prs === true;
      // Absent means off: a CLI too old to send the field must not read as
      // team-enabled, or the UI would offer a team the CLI will refuse.
      const teamEnabled = data.team_enabled === true;
      const disallowedTabTypes = Array.isArray(data.disallowed_tab_types)
        ? (data.disallowed_tab_types as string[])
        : [];
      if (sessionId) {
        set((state) => ({
          projectFlags: {
            ...state.projectFlags,
            [sessionId]: { autoApproveTodos, autoMergePrs, teamEnabled, disallowedTabTypes },
          },
        }));
      }
      break;
    }

    case "project_policy_changed": {
      const sessionId = data.session_id as string | undefined;
      const raw = data.policy as Record<string, unknown> | undefined;
      if (sessionId && raw) {
        const policy: EffectiveProjectPolicy = {
          teamAvailable: raw.team_available === true,
          allowedLaunchProfiles: Array.isArray(raw.allowed_launch_profiles)
            ? raw.allowed_launch_profiles as string[]
            : [],
          version: typeof raw.version === "number" ? raw.version : 0,
          projectSuspended: raw.project_suspended === true,
          noncompliantPaneIds: Array.isArray(data.noncompliant_pane_ids)
            ? data.noncompliant_pane_ids as number[]
            : [],
        };
        set((state) => ({
          projectPolicies: { ...state.projectPolicies, [sessionId]: policy },
        }));
        // Only suspension is announced. Panes outside the allowlist used to be
        // announced too, on every entry to the project, naming pane numbers and
        // asserting they could not be relaunched — which is no longer true and
        // was never actionable by the person reading it. The ids still reach
        // the policy card, where the profiles they refer to are listed.
        if (policy.projectSuspended) {
          get().showToast("This project is suspended by a cluster administrator", "error");
        }
      }
      break;
    }

    case "pr_created": {
      const url = data.url as string | undefined;
      const error = data.error as string | undefined;
      const { showToast } = get();
      if (url) {
        // Toast as info so it stays around a bit; user clicks the URL
        // from the toast to open the PR on GitHub.
        showToast(`PR created: ${url}`, "success");
        if (typeof window !== "undefined") {
          window.open(url, "_blank", "noopener");
        }
      } else {
        showToast(`PR create failed: ${error ?? "unknown error"}`, "error");
      }
      break;
    }

    case "local_project_registered": {
      const requestId = data.request_id as string;
      const operation = get().pendingInstances[requestId];
      if (!operation || operation.source !== "local" || operation.status !== "pending" || operation.machineId !== data.machine_id) break;
      const result = data.result as { status: string; error?: string; project?: Record<string, unknown> } | undefined;
      if (result?.status === "failed" && typeof result.error === "string") {
        set((state) => ({ pendingInstances: {
          ...state.pendingInstances,
          [requestId]: { ...operation, status: "failed", error: result.error },
        } }));
      } else if (result?.status === "registered" && result.project
        && typeof result.project.project_id === "string" && typeof result.project.path === "string"
        && typeof result.project.is_running === "boolean") {
        const project = result.project;
        set((state) => ({ pendingInstances: {
          ...state.pendingInstances,
          [requestId]: { ...operation, status: "registered", project: {
            projectId: project.project_id as string,
            name: project.name as string | undefined,
            path: project.path as string,
            isRunning: project.is_running as boolean,
            pid: project.pid as number | undefined,
            memoryKb: project.memory_kb as number | undefined,
            lastError: project.last_error as string | undefined,
          } },
        } }));
        get().listMachines();
      }
      break;
    }

    case "project_instance_created": {
      if (applyCloneAndAddCreated(data, set, get)) break;
      const error = data.error as string | undefined;
      const requestId = data.request_id as string | undefined;
      const { showToast } = get();
      // Drop the placeholder now that the real project exists (or failed).
      // Correlating by request_id matters when several creations overlap —
      // clearing the whole map would strand the others as permanent spinners.
      const pending = requestId ? get().pendingInstances[requestId] : undefined;
      if (!pending || pending.source !== "clone" || pending.machineId !== data.machine_id) break;
      if (requestId) {
        set((state) => {
          const next = { ...state.pendingInstances };
          delete next[requestId];
          return { pendingInstances: next };
        });
      }
      const name = pending?.instanceName;
      if (error) {
        showToast(
          name ? `Creating ${name} failed: ${error}` : `New instance failed: ${error}`,
          "error",
        );
      } else {
        showToast(
          name ? `${name} created and starting…` : "New instance created and starting…",
          "success",
        );
        // Refresh the machine list so the new running project appears.
        get().listMachines();
      }
      break;
    }

    case "pane_status": {
      // Track every attached session for the mobile session cards, but only
      // apply a pane pill to the foreground session below.
      const msgSessionId = data.session_id as string | undefined;
      const curSessionId = get().sessionId;
      const paneType = data.pane_type as string | undefined;
      const paneId = normalizePaneId(paneType, data.pane_id as number | undefined);
      const status = data.status as string | null;
      const awaitingAnswer = paneIsAwaitingAnswerStatus(status);
      const isWorking = paneIsWorkingStatus(status);
      const modeHint = normalizePaneModeHint(paneType);
      const observedAt = new Date().toISOString();

      if (paneId) {
        if (msgSessionId) {
          set((state) => {
            const workingPanesBySession = new Map(state.workingPanesBySession);
            const workingPanes = new Set(workingPanesBySession.get(msgSessionId) ?? []);
            if (isWorking) workingPanes.add(paneId);
            else workingPanes.delete(paneId);
            if (workingPanes.size > 0) workingPanesBySession.set(msgSessionId, workingPanes);
            else workingPanesBySession.delete(msgSessionId);
            return {
              workingPanesBySession,
              sessions: state.sessions.map((session) => session.id === msgSessionId
                ? {
                    ...session,
                    isWorking: workingPanes.size > 0,
                    panes: session.panes?.map((pane) => {
                      if (pane.pane_id !== paneId) return pane;
                      return {
                        ...pane,
                        is_working: isWorking,
                        awaiting_answer: awaitingAnswer,
                        idle_since: status
                          ? undefined
                          : pane.is_working || !pane.idle_since
                            ? observedAt
                            : pane.idle_since,
                      };
                    }),
                  }
                : session),
            };
          });
        }
        if (msgSessionId && curSessionId && msgSessionId !== curSessionId) break;
        set((state) => ({
          paneStatuses: { ...state.paneStatuses, [paneId]: status },
          paneModes: modeHint
            ? mergePaneModeHints(state, { [paneKey(paneId)]: modeHint })
            : state.paneModes,
          // Legacy compat
          interactiveStatus: paneId === PANE_ID_INTERACTIVE ? status : state.interactiveStatus,
          deadloopStatus: paneId === PANE_ID_DEADLOOP ? status : state.deadloopStatus,
        }));
      }
      break;
    }

    case "pane_list": {
      const msgSid = data.session_id as string | undefined;
      const curSid = get().sessionId;
      // A routed launch is done once its instance lists the tab, in whichever
      // session that is.
      if (msgSid && Array.isArray(data.panes)) {
        const listedPaneIds = new Set(
          (data.panes as PaneConfig[]).map((pane) => pane.pane_id),
        );
        set((state) => {
          const addPaneRequests = withoutAddPaneRequests(
            state.addPaneRequests,
            (request) => request.sessionId === msgSid
              && request.status === "routed"
              && request.paneId != null
              && listedPaneIds.has(request.paneId),
          );
          return addPaneRequests === state.addPaneRequests ? {} : { addPaneRequests };
        });
      }
      // Autopilot state is held for every attached session, so it is pruned
      // to the roster of whichever session this list is for.
      {
        const rosterSid = msgSid ?? curSid;
        if (rosterSid && Array.isArray(data.panes)) {
          const listedPaneIds = new Set(
            (data.panes as PaneConfig[]).map((pane) => pane.pane_id),
          );
          set((state) => pruneAutopilotToRoster(state, rosterSid, listedPaneIds));
        }
      }
      // Drop pane_list events for sessions we're not currently viewing.
      if (msgSid && curSid && msgSid !== curSid) {
        break;
      }
      const panes = ((data.panes as PaneConfig[]) || []).map((pane) => ({
        ...pane,
        provider: normalizeProvider(pane.provider) ?? "claude",
      }));
      const paneModes = panes.reduce<Record<string, PaneType>>((acc, pane) => {
        acc[paneKey(pane.pane_id)] = pane.mode;
        return acc;
      }, {});
      // Sync is_paused from pane configs to pausedPanes state
      const pausedPaneIds = panes.filter((p) => p.is_paused).map((p) => p.pane_id);
      set((state) => {
        // Acknowledge pending label renames when the CLI's list now
        // reflects the requested label. Only clear on positive match
        // — if the CLI still has the old label, keep the entry and
        // let flushPendingLabels retry it on the next reconnect.
        const stillPending = state.pendingLabels.filter((p) => {
          const match = panes.find((pane) => pane.pane_id === p.paneId);
          return !match || match.label !== p.label;
        });
        const labelsChanged = stillPending.length !== state.pendingLabels.length;
        // If the CLI's list would clobber a still-pending optimistic
        // rename, keep the optimistic label on paneConfigs and let
        // flushPendingLabels drive it home. Otherwise trust the CLI.
        const pendingByPane = new Map(stillPending.map((p) => [p.paneId, p.label] as const));
        const merged = panes.map((pane) => {
          const kept = pendingByPane.get(pane.pane_id);
          return kept ? { ...pane, label: kept } : pane;
        });
        // Forget panes the roster no longer lists. Tab synthesis unions the
        // keys of these records, so a closed pane left behind here comes back
        // as a ghost tab; pane ids are also reused, so a later pane would
        // otherwise inherit a dead one's messages and status. Only keys absent
        // from the roster are dropped — surviving panes keep their buckets
        // untouched, since this handler fires on every start/stop transition.
        const liveKeys = new Set(merged.map((pane) => paneKey(pane.pane_id)));
        const keepLiveKeys = <T,>(record: Record<string, T>): Record<string, T> => {
          const kept = Object.fromEntries(
            Object.entries(record).filter(([key]) => liveKeys.has(key)),
          );
          // Preserve identity when nothing was dropped, so subscribers that
          // compare by reference do not re-render on every roster broadcast.
          return Object.keys(kept).length === Object.keys(record).length ? record : kept;
        };
        const ompQuestions = new Map([...state.ompQuestions].filter(([, question]) =>
          question.sessionId !== curSid || liveKeys.has(paneKey(question.paneId))));
        saveOmpQuestionStates(ompQuestions);

        const patch: Partial<AppState> = {
          paneConfigs: merged,
          ompQuestions,
          // An empty roster is a real answer, not the absence of one.
          paneListReceived: true,
          paneModes,
          paneMessages: keepLiveKeys(state.paneMessages),
          paneHasMore: keepLiveKeys(state.paneHasMore),
          paneStatuses: keepLiveKeys(state.paneStatuses),
          pausedPanes: pausedPaneIds,
          isDeadloopPaused: pausedPaneIds.includes(PANE_ID_DEADLOOP),
        };
        if (labelsChanged) {
          savePendingLabels(stillPending);
          patch.pendingLabels = stillPending;
        }
        return patch;
      });
      break;
    }

    case "output": {
      const outputType = parseOutputType(data.output_type as Record<string, unknown> | undefined);
      const message: Message = {
        id: generateId(),
        role: "assistant",
        content: data.content as string,
        timestamp: new Date(),
        outputType,
      };
      const paneType = data.pane_type as string | undefined;
      const paneId = data.pane_id as number | string | undefined;
      updatePaneModeHint(set, get, paneType, paneId);
      addMessageWithPaneRouting(set, get, message, paneType, paneId);
      break;
    }

    case "error": {
      const message = typeof data.message === "string" ? data.message : "Unknown server error";
      console.error("Server error:", message);
      // Per-pane views do not render the legacy global message list, which
      // made policy and delivery failures look like buttons that did nothing.
      // Keep the system message for history compatibility and also surface an
      // immediate, view-independent alert.
      get().showToast(message, "error");
      const errorMessage: Message = {
        id: generateId(),
        role: "system",
        content: message,
        timestamp: new Date(),
        outputType: { type: "error" },
      };
      set((state) => ({ messages: [...state.messages, errorMessage] }));
      break;
    }

    case "project_access_changed": {
      const projectId = data.project_id as string | undefined;
      const change = data.change as "transferred" | "revoked" | "deleted" | undefined;
      if (!projectId || !change) break;
      if (change === "transferred") {
        const role = data.role === "owner" ? "owner" : "user";
        set((state) => ({
          sessions: state.sessions.map((session) =>
            (session.projectId ?? session.id) === projectId
              ? {
                  ...session,
                  shareRole: role,
                  isShared: role === "user",
                }
              : session,
          ),
        }));
      } else {
        get().forgetProject(projectId, { deleted: change === "deleted" });
      }
      get().listSessions();
      break;
    }

    case "sessions": {
      const sessions = (data.sessions as Array<Record<string, unknown>>) || [];
      const parsedSessions: SessionInfo[] = sessions.map((s) => ({
        id: s.id as string,
        projectId: (s.project_id as string | undefined) ?? (s.id as string),
        cliClientId: s.cli_client_id as string | undefined,
        workingDir: s.working_dir as string | undefined,
        hostname: s.hostname as string | undefined,
        gitRemote: s.git_remote as string | undefined,
        gitRemoteUrl: s.git_remote_url as string | undefined,
        status: s.status as string,
        createdAt: s.created_at as string | undefined,
        isShared: s.is_shared as boolean | undefined,
        ownerEmail: s.owner_email as string | undefined,
        shareRole: s.share_role === "owner" ? "owner" : s.share_role ? "user" : undefined,
        isActive: s.is_active as boolean | undefined,
        isWorking: s.is_working as boolean | undefined,
        panes: Array.isArray(s.panes) ? (s.panes as SessionPaneSummary[]) : undefined,
        instances: parseSessionInstances(s.instances),
        openState: parseOpenState(s.open_state),
      }));

      set((state) => {
        for (const session of parsedSessions) {
          session.panes = withRosterCodexInstances(state, session.id, session.panes);
        }
        const workingPanesBySession = new Map(state.workingPanesBySession);
        for (const session of parsedSessions) {
          if (session.panes) {
            const workingPaneIds = new Set(
              session.panes
                .filter((pane) => pane.is_working === true)
                .map((pane) => pane.pane_id),
            );
            if (workingPaneIds.size > 0) {
              workingPanesBySession.set(session.id, workingPaneIds);
            } else {
              workingPanesBySession.delete(session.id);
            }
          } else if (!session.isWorking) {
            workingPanesBySession.delete(session.id);
          }
        }
        const allowedSessionIds = new Set(parsedSessions.map((session) => session.id));
        for (const sessionId of workingPanesBySession.keys()) {
          if (!allowedSessionIds.has(sessionId)) workingPanesBySession.delete(sessionId);
        }
        const next: Partial<AppState> = { sessions: parsedSessions, workingPanesBySession };
        if (state.sessionId) {
          const currentSession = parsedSessions.find((s) => s.id === state.sessionId);
          if (currentSession?.panes) {
            const paneStatuses = { ...state.paneStatuses };
            for (const pane of currentSession.panes) {
              if (pane.awaiting_answer) {
                paneStatuses[paneKey(pane.pane_id)] = PANE_STATUS_PENDING_ANSWER;
              } else if (pane.is_working === false) {
                delete paneStatuses[paneKey(pane.pane_id)];
              }
            }
            next.paneStatuses = paneStatuses;
          } else if (currentSession?.isWorking === false) {
            // The list snapshot and pane pills describe the same server-side
            // status cache. Heal a missed idle-clear frame instead of letting
            // the authoritative list say Idle while the conversation keeps a
            // stale Working pill.
            next.paneStatuses = {};
          }
          if (currentSession?.isActive != null) {
            // Keep attachment status aligned with server truth for this session.
            // This prevents stale "attached" UI state after a CLI crashes.
            next.isAttached = Boolean(currentSession.isActive);
          }
          const preferredCliClientId = liveSessionCliClientId(
            state.cliClients,
            state.sessionId,
            currentSession?.cliClientId,
            state.cliClientId,
          ) ?? currentSession?.cliClientId ?? null;

          if (preferredCliClientId && state.cliClientId !== preferredCliClientId) {
            next.cliClientId = preferredCliClientId;
            if (typeof window !== "undefined") {
              localStorage.setItem("apas_cli_client_id", preferredCliClientId);
            }
          }
        }
        return next;
      });
      break;
    }

    case "session_messages": {
      const messages = (data.messages as Array<Record<string, unknown>>) || [];
      // Ack pending sends whose text already shows up in this batch.
      // Covers the post-refresh flow where the original input reached
      // the server but the optimistic placeholder is gone: without this
      // ack, the next reconnect would replay it and the user would see
      // a duplicate copy of their own input.
      const responseSidForAck = data.session_id as string | undefined;
      if (responseSidForAck) {
        const now = Date.now();
        set((state) => {
          const nextPending = state.pendingSends.filter((p) => {
            if (p.sessionId !== responseSidForAck) return true;
            if (now - p.createdAt > 10 * 60_000) return false;
            return !messages.some(
              (m) => m.role === "user" && m.content === p.text,
            );
          });
          if (nextPending.length === state.pendingSends.length) return {};
          savePendingSends(nextPending);
          return { pendingSends: nextPending };
        });
      }
      const hasMore = data.has_more as boolean || false;
      const isCatchup = data.catchup === true;

      // Drop stale responses — if the response is for a different session
      // than the one we're currently viewing, ignore it entirely (do NOT
      // overwrite sessionId or panes). Catchup is exempt: it's allowed to
      // land in the sessionCache for background tabs so they stay current
      // without the user clicking in.
      const responseSessionId = data.session_id as string | undefined;
      const currentSessionId = get().sessionId;
      if (
        !isCatchup &&
        responseSessionId &&
        currentSessionId &&
        responseSessionId !== currentSessionId
      ) {
        break;
      }

      const { isLoadingMore, loadingMorePane } = get();

      // Check if any messages have pane_type or pane_id - if so, enable dual pane
      const hasPaneType = messages.some((m) => m.pane_type || m.pane_id);
      if (hasPaneType) {
        set({ isDualPane: true });
      }

      // Pre-pass: populate toolNameMap from every tool_use in this
      // batch BEFORE mapping to Message objects. Without this, a
      // paginated / load-more fetch that delivers a tool_result whose
      // matching tool_use lives in an earlier (already-loaded or
      // not-yet-loaded) page falls back to
      // `tool: toolUseId` at line "tool: toolNameMap.get(toolUseId) ||
      // toolUseId" — which breaks the AssistantMessage router's
      // by-name filter for AskUserQuestion and leaks the raw
      // "User cancelled the question by sending a new prompt." body
      // into the chat as a red ToolCard.
      for (const m of messages) {
        if ((m.message_type as string) !== "tool_use") continue;
        try {
          const t = JSON.parse(m.content as string) as { id?: string; name?: string };
          if (t.id && t.name) toolNameMap.set(t.id, t.name);
        } catch {
          // Malformed tool_use content — skip; the per-message map
          // pass below will catch it (or fall back to text).
        }
      }
      const parsedMessages: Message[] = messages.map((m) => {
        const messageType = m.message_type as string || "text";
        const content = m.content as string;
        let outputType: OutputType;
        let displayContent = content;

        if (messageType === "tool_use") {
          try {
            const toolData = JSON.parse(content);
            outputType = {
              type: "tool_use",
              tool: toolData.name as string,
              input: toolData.input,
              toolUseId: toolData.id as string | undefined,
            };
            displayContent = `Using ${toolData.name}: ${JSON.stringify(toolData.input)}`;
            // Store id→name mapping so tool_result can look it up
            if (toolData.id && toolData.name) {
              toolNameMap.set(toolData.id as string, toolData.name as string);
            }
          } catch {
            outputType = { type: "text" };
          }
        } else if (messageType === "tool_result") {
          try {
            const resultData = JSON.parse(content);
            const toolUseId = resultData.tool_use_id as string;
            outputType = {
              type: "tool_result",
              tool: parseOmpQuestionResult(resultData.content) ? "AskUserQuestion" : toolNameMap.get(toolUseId) || toolUseId,
              success: !resultData.is_error,
              toolUseId,
            };
            displayContent = resultData.content as string || content;
            // A tool_result for an AskUserQuestion in the loaded history means
            // the question RESOLVED on the server — the answer landed, or it
            // was cancelled (e.g. the pane restarted). Either way it's no
            // longer open, so clear any pending retry: this is the
            // watermark-style reconciliation that lets the retransmit run
            // with no TTL (it stops as soon as history shows the question
            // closed). Recover the submitted answers for the card's state
            // only when the result actually carries them (a cancel doesn't).
            if (toolUseId && !toolUseId.startsWith("omp:") && toolNameMap.get(toolUseId) === "AskUserQuestion") {
              const resultObj =
                resultData.tool_use_result &&
                typeof resultData.tool_use_result === "object"
                  ? (resultData.tool_use_result as Record<string, unknown>)
                  : undefined;
              const answers =
                (resultObj?.answers as Record<string, string> | undefined) ??
                // A terminal pane has no control_response to echo a structured
                // answer back: its answer is whatever the provider wrote in
                // its own transcript, as prose. Parse it, because what was
                // recorded is the truth and what we submitted is only a hope —
                // the keystrokes that carried it were written blind.
                parseRecordedAnswers(displayContent);
              set((state) => {
                const patch: Partial<AppState> = {};
                const previous = state.answeredQuestions.get(toolUseId);
                const differs =
                  !!answers &&
                  (!previous ||
                    Object.keys(answers).some((q) => previous[q] !== answers[q]));
                if (answers && typeof answers === "object" && differs) {
                  const nextMap = new Map(state.answeredQuestions);
                  nextMap.set(toolUseId, answers);
                  saveAnsweredQuestions(nextMap);
                  patch.answeredQuestions = nextMap;
                }
                const trimmed = state.pendingAnswers.filter((p) => p.toolUseId !== toolUseId);
                if (trimmed.length !== state.pendingAnswers.length) {
                  savePendingAnswers(trimmed);
                  patch.pendingAnswers = trimmed;
                }
                return patch;
              });
            }
          } catch {
            outputType = { type: "text" };
          }
        } else if (messageType === "result" || messageType === "system") {
          outputType = { type: "system" };
        } else {
          outputType = { type: "text" };
        }

        const rawRole = m.role as string;
        const role: "user" | "assistant" | "system" = rawRole === "tool" ? "assistant" : rawRole as "user" | "assistant" | "system";

        return {
          id: m.id as string,
          role,
          content: displayContent,
          timestamp: new Date(m.created_at as string || Date.now()),
          serverCreatedAt: m.created_at as string | undefined,
          outputType,
          sessionId: responseSessionId,
          paneId: normalizePaneId(m.pane_type as string | undefined, m.pane_id as number | undefined) ?? undefined,
        };
      });

      // Route messages to correct panes using pane_id
      const { isDualPane } = get();
      const paneMsgBuckets: Record<string, Message[]> = {};
      const mainMsgs: Message[] = [];
      const paneModeHints: Record<string, PaneType> = {};

      messages.forEach((m, i) => {
        const rawPaneType = m.pane_type as string | undefined;
        const paneId = normalizePaneId(rawPaneType, m.pane_id as number | undefined);
        const msg = parsedMessages[i];
        reconcileOmpQuestion(set, msg);
        if (paneId) {
          if (!paneMsgBuckets[paneId]) paneMsgBuckets[paneId] = [];
          paneMsgBuckets[paneId].push(msg);
          const modeHint = normalizePaneModeHint(rawPaneType);
          if (modeHint) {
            paneModeHints[paneKey(paneId)] = modeHint;
          }
        } else {
          mainMsgs.push(msg);
        }
      });
      const hasPaneModeHints = Object.keys(paneModeHints).length > 0;

      // Bootstrap per-pane watermarks from the loaded payload — find
      // each pane's max created_at and bump. sessionLastCreatedAt
      // re-derives as the MIN across panes inside bumpWatermark.
      if (responseSessionId) {
        const perPaneMax: Map<number | null, string> = new Map();
        for (const m of messages) {
          const ts = m.created_at as string | undefined;
          if (!ts) continue;
          const rawPaneType = m.pane_type as string | undefined;
          const rawPaneId = m.pane_id as number | undefined;
          const numericPane = normalizePaneId(rawPaneType, rawPaneId);
          const key: number | null = typeof numericPane === "number" ? numericPane : null;
          const prev = perPaneMax.get(key);
          if (!prev || ts > prev) perPaneMax.set(key, ts);
        }
        for (const [key, ts] of perPaneMax) {
          bumpWatermark(set, responseSessionId, key, ts);
        }
      }

      if (isCatchup) {
        // Reconnect tail: server filtered to `created_at > lastSeen`, so no
        // overlap with the live state is expected. Append (dedupe by id is
        // belt-and-suspenders; live IDs are client-random and won't match
        // storage IDs anyway, so the filter is what's actually keeping
        // duplicates out).
        const targetSid = responseSessionId;
        if (!targetSid) break;
        // Compute the new high-water mark for sessionLastCreatedAt.
        let maxCreatedAt: string | undefined;
        for (const m of messages) {
          const ts = m.created_at as string | undefined;
          if (ts && (!maxCreatedAt || ts > maxCreatedAt)) maxCreatedAt = ts;
        }

        if (targetSid === currentSessionId) {
          set((state) => {
            const newPaneMessages = { ...state.paneMessages };
            for (const [paneId, msgs] of Object.entries(paneMsgBuckets)) {
              const existing = newPaneMessages[paneId] || [];
              const existingIds = new Set(existing.map((m) => m.id));
              const tail = msgs.filter((m) => !existingIds.has(m.id));
              if (tail.length > 0) {
                newPaneMessages[paneId] = mergeOmpQuestionMessages([...existing, ...tail]);
              }
            }
            const existingMainIds = new Set(state.messages.map((m) => m.id));
            const mainTail = mainMsgs.filter((m) => !existingMainIds.has(m.id));
            const updates: Partial<AppState> = {
              paneMessages: newPaneMessages,
              deadloopMessages:
                newPaneMessages[paneKey(PANE_ID_DEADLOOP)] || state.deadloopMessages,
              interactiveMessages:
                newPaneMessages[paneKey(PANE_ID_INTERACTIVE)] || state.interactiveMessages,
            };
            if (mainTail.length > 0) {
              updates.messages = [...state.messages, ...mainTail];
            }
            // Per-pane watermark bumps happen below outside this set()
            // so the MIN re-derivation sees a consistent snapshot.
            if (state.reconnectWatermarks.has(targetSid)) {
              const nextRecon = new Map(state.reconnectWatermarks);
              nextRecon.delete(targetSid);
              updates.reconnectWatermarks = nextRecon;
            }
            return updates;
          });
          // Bump per-pane watermarks from the catchup payload (replaces
          // the old session-level maxCreatedAt bump — using the max
          // would advance the watermark past slower panes' tails).
          if (targetSid) {
            const perPaneMax: Map<number | null, string> = new Map();
            for (const m of messages) {
              const ts = m.created_at as string | undefined;
              if (!ts) continue;
              const numericPane = normalizePaneId(
                m.pane_type as string | undefined,
                m.pane_id as number | undefined,
              );
              const key: number | null = typeof numericPane === "number" ? numericPane : null;
              const prev = perPaneMax.get(key);
              if (!prev || ts > prev) perPaneMax.set(key, ts);
            }
            for (const [key, ts] of perPaneMax) {
              bumpWatermark(set, targetSid, key, ts);
            }
          }
        } else {
          // Cached background session — apply tail to the snapshot so when
          // the user opens that tab next they see what claude did while
          // they were elsewhere.
          set((state) => {
            const cached = state.sessionCache.get(targetSid);
            if (!cached) return {};
            const newPaneMessages = { ...cached.paneMessages };
            for (const [paneId, msgs] of Object.entries(paneMsgBuckets)) {
              const cur = newPaneMessages[paneId] || [];
              const curIds = new Set(cur.map((m) => m.id));
              const tail = msgs.filter((m) => !curIds.has(m.id));
              if (tail.length > 0) newPaneMessages[paneId] = mergeOmpQuestionMessages([...cur, ...tail]);
            }
            const cache = new Map(state.sessionCache);
            cache.set(targetSid, {
              ...cached,
              paneMessages: newPaneMessages,
              cachedAt: Date.now(),
            });
            const updates: Partial<AppState> = { sessionCache: cache };
            // Per-pane watermark bumps happen below.
            if (state.reconnectWatermarks.has(targetSid)) {
              const nextRecon = new Map(state.reconnectWatermarks);
              nextRecon.delete(targetSid);
              updates.reconnectWatermarks = nextRecon;
            }
            return updates;
          });
          if (targetSid) {
            const perPaneMax: Map<number | null, string> = new Map();
            for (const m of messages) {
              const ts = m.created_at as string | undefined;
              if (!ts) continue;
              const numericPane = normalizePaneId(
                m.pane_type as string | undefined,
                m.pane_id as number | undefined,
              );
              const key: number | null = typeof numericPane === "number" ? numericPane : null;
              const prev = perPaneMax.get(key);
              if (!prev || ts > prev) perPaneMax.set(key, ts);
            }
            for (const [key, ts] of perPaneMax) {
              bumpWatermark(set, targetSid, key, ts);
            }
          }
        }
        break;
      }

      if (isLoadingMore) {
        // Prepend older messages
        if (isDualPane || hasPaneType) {
          set((state) => {
            const newPaneMessages = { ...state.paneMessages };
            for (const [paneId, msgs] of Object.entries(paneMsgBuckets)) {
              newPaneMessages[paneId] = mergeOmpQuestionMessages([...msgs, ...(newPaneMessages[paneId] || [])]);
            }

            const updates: Partial<AppState> = {
              messages: [...mainMsgs, ...state.messages],
              paneMessages: newPaneMessages,
              deadloopMessages: newPaneMessages[paneKey(PANE_ID_DEADLOOP)] || state.deadloopMessages,
              interactiveMessages: newPaneMessages[paneKey(PANE_ID_INTERACTIVE)] || state.interactiveMessages,
              isLoadingMore: false,
              loadingMorePane: null,
            };

            if (hasPaneModeHints) {
              updates.paneModes = mergePaneModeHints(state, paneModeHints);
            }

            // Update the appropriate hasMore flag
            if (loadingMorePane) {
              updates.paneHasMore = { ...state.paneHasMore, [loadingMorePane]: hasMore };
              if (loadingMorePane === PANE_ID_DEADLOOP) updates.hasMoreDeadloop = hasMore;
              if (loadingMorePane === PANE_ID_INTERACTIVE) updates.hasMoreInteractive = hasMore;
            } else {
              updates.hasMoreMessages = hasMore;
            }

            return updates;
          });
        } else {
          if (hasPaneModeHints) {
            set((state) => {
              const paneModes = mergePaneModeHints(state, paneModeHints);
              return paneModes === state.paneModes ? {} : { paneModes };
            });
          }
          get().prependMessages(parsedMessages, hasMore);
        }
      } else if (isDualPane || hasPaneType) {
        // Replace the range covered by each pane's history read. Live frames
        // have different IDs from stored rows and can arrive while that read
        // is in flight, so retain confirmed messages beyond its upper bound.
        const { paneModes: existingPaneModes, paneMessages: existingPaneMessages, paneHasMore: existingPaneHasMore, messages: existingMessages } = get();
        const newPaneMessages: Record<string, Message[]> = { ...existingPaneMessages };
        const newPaneHasMore: Record<string, boolean> = { ...existingPaneHasMore };
        for (const [paneId, msgs] of Object.entries(paneMsgBuckets)) {
          const existing = existingPaneMessages[paneId] || [];
          if (existing.length === 0) {
            // First load for this pane — accept the server snapshot.
            newPaneMessages[paneId] = mergeOmpQuestionMessages(msgs);
            newPaneHasMore[paneId] = hasMore;
          } else if (msgs.length > 0) {
            // Both history routes return each pane's rows oldest first.
            const first = msgs[0];
            const last = msgs[msgs.length - 1];
            const older = existing.filter((m) => m.serverCreatedAt && first.serverCreatedAt
              ? m.serverCreatedAt < first.serverCreatedAt
              : m.timestamp < first.timestamp);
            const newer = existing.filter((m) => m.serverCreatedAt && last.serverCreatedAt
              && m.serverCreatedAt > last.serverCreatedAt);
            newPaneMessages[paneId] = mergeOmpQuestionMessages([...older, ...msgs, ...newer]);
            newPaneHasMore[paneId] = older.length > 0 || hasMore;
          }
        }
        // Same rule for the legacy single-pane bucket.
        const effectiveMessages = existingMessages.length === 0 ? mainMsgs : existingMessages;
        set({
          sessionId: data.session_id as string,
          messages: effectiveMessages,
          paneMessages: newPaneMessages,
          paneHasMore: newPaneHasMore,
          deadloopMessages: newPaneMessages[paneKey(PANE_ID_DEADLOOP)] || [],
          interactiveMessages: newPaneMessages[paneKey(PANE_ID_INTERACTIVE)] || [],
          hasMoreMessages: existingMessages.length === 0 ? hasMore : get().hasMoreMessages,
          hasMoreDeadloop: newPaneHasMore[paneKey(PANE_ID_DEADLOOP)] || false,
          hasMoreInteractive: newPaneHasMore[paneKey(PANE_ID_INTERACTIVE)] || false,
          paneModes: hasPaneModeHints
            ? mergePaneModeHints(get(), paneModeHints)
            : existingPaneModes,
          isDualPane: true,
        });
        // Clear in-flight markers for panes we just got data for.
        // Panes the response was filtered to but returned empty don't
        // show up in paneMsgBuckets — those get cleared by the timeout
        // fallback set up in loadPaneMessagesIfNeeded.
        if (Object.keys(paneMsgBuckets).length > 0) {
          set((state) => {
            const next = new Set(state.paneLoadingInitial);
            for (const k of Object.keys(paneMsgBuckets)) {
              const pid = Number.parseInt(k, 10);
              if (Number.isFinite(pid)) next.delete(pid);
            }
            return { paneLoadingInitial: next };
          });
        }
      } else {
        // Initial load - single pane mode. Same "trust local" rule:
        // if we already have messages, ignore the server snapshot to
        // avoid the random-ID-vs-storage-ID duplicate-merge bug.
        set((state) => ({
          sessionId: data.session_id as string,
          messages: state.messages.length === 0 ? parsedMessages : state.messages,
          hasMoreMessages: state.messages.length === 0 ? hasMore : state.hasMoreMessages,
          paneModes: hasPaneModeHints
            ? mergePaneModeHints(state, paneModeHints)
            : state.paneModes,
        }));
      }
      break;
    }

    case "terminal_conversation_recorded": {
      // Only a transcript acknowledgement can clear a delivery. Text matches
      // and UserInput echoes cannot distinguish a prompt from a swallowed paste.
      const deliveries = get().pendingTerminalDeliveries.filter((entry) => !(
        entry.id === data.client_msg_id
        && entry.sessionId === data.session_id
        && entry.paneId === data.pane_id
      ));
      saveTerminalDeliveries(deliveries);
      set({ pendingTerminalDeliveries: deliveries });
      break;
    }

    case "user_input": {
      const msgSessionId = data.session_id as string | undefined;
      const paneType = data.pane_type as string | undefined;
      const paneId = data.pane_id as number | string | undefined;
      const text = data.text as string;
      const isCurrentSession = !msgSessionId || msgSessionId === get().sessionId;

      // Track per-pane watermark for catchup (see stream_message).
      const serverCreatedAt = data.created_at as string | undefined;
      if (serverCreatedAt && msgSessionId) {
        const numericPane =
          typeof paneId === "number"
            ? paneId
            : typeof paneId === "string"
              ? Number.parseInt(paneId, 10)
              : null;
        const paneIdForBump = Number.isFinite(numericPane as number)
          ? (numericPane as number)
          : null;
        bumpWatermark(set, msgSessionId, paneIdForBump, serverCreatedAt);
      }

      // Server bounce of our own input: claim the optimistic slot the
      // send handler placed locally. Prefer exact client_msg_id match
      // (the id we sent rides back on the echo); fall back to content +
      // recency + the "optimistic-" id prefix for older servers. Strip
      // the prefix so a later duplicate user_input with the same text
      // doesn't re-claim this slot.
      const clientMsgId = data.client_msg_id as string | undefined;
      if (isCurrentSession) {
        const normalizedPaneId = normalizePaneId(paneType, normalizeRawPaneId(paneId));
        if (normalizedPaneId != null) {
          const key = paneKey(normalizedPaneId);
          const bucket = get().paneMessages[key] || [];
          // Duplicate echo of an already-claimed send (e.g. the server's
          // re-ack of a retransmit): the optimistic slot was claimed and
          // the prefix stripped, so the message id IS the client_msg_id.
          // Drop the echo instead of appending a second copy.
          if (clientMsgId && bucket.some((m) => m.id === clientMsgId)) {
            const nextPending = get().pendingSends.filter((p) => p.id !== clientMsgId);
            if (nextPending.length !== get().pendingSends.length) {
              savePendingSends(nextPending);
              set({ pendingSends: nextPending });
            }
            break;
          }
          const now = Date.now();
          const idx = bucket.findIndex((m) => {
            if (m.role !== "user" || !m.id.startsWith("optimistic-")) return false;
            if (clientMsgId) return m.id === `optimistic-${clientMsgId}`;
            return m.content === text && now - m.timestamp.getTime() < 30_000;
          });
          if (idx >= 0) {
            const ackedSendId = bucket[idx].id.replace(/^optimistic-/, "");
            set((state) => {
              const updated = [...(state.paneMessages[key] || [])];
              const orig = updated[idx];
              if (orig) {
                updated[idx] = {
                  ...orig,
                  id: orig.id.replace(/^optimistic-/, ""),
                  ...(serverCreatedAt ? { serverCreatedAt, timestamp: new Date(serverCreatedAt) } : {}),
                  // An attempt sent before a refusal arrived can still be
                  // delivered once the machine runs again: the echo stands.
                  deliveryError: undefined,
                };
              }
              const nextPending = state.pendingSends.filter(
                (p) => p.id !== ackedSendId,
              );
              if (nextPending.length !== state.pendingSends.length) {
                savePendingSends(nextPending);
              }
              const next: Partial<AppState> = {
                paneMessages: { ...state.paneMessages, [key]: updated },
                pendingSends: nextPending,
              };
              if (normalizedPaneId === PANE_ID_DEADLOOP) next.deadloopMessages = updated;
              if (normalizedPaneId === PANE_ID_INTERACTIVE) next.interactiveMessages = updated;
              return next;
            });
            updatePaneModeHint(set, get, paneType, paneId);
            break;
          }
        }
      }

      const userMessage: Message = {
        id: generateId(),
        role: "user",
        content: text,
        timestamp: new Date(),
        outputType: { type: "text" },
      };
      // updatePaneModeHint touches the current-session state; only run
      // it for the active session (other sessions track this in their
      // cache snapshot).
      if (isCurrentSession) {
        updatePaneModeHint(set, get, paneType, paneId);
      }
      routeMessage(set, get, userMessage, msgSessionId, paneType, paneId, serverCreatedAt);
      // Ack any pending-send entry that matches this echo — covers the
      // post-refresh case where the optimistic placeholder is gone (it
      // wasn't persisted) but the queued retry needs to be cleared so
      // the next reconnect doesn't replay it again.
      if (msgSessionId) {
        const now = Date.now();
        const nextPending = get().pendingSends.filter((p) => {
          if (clientMsgId && p.id === clientMsgId) return false;
          return !(
            p.sessionId === msgSessionId &&
            p.text === text &&
            now - p.createdAt < 10 * 60_000
          );
        });
        if (nextPending.length !== get().pendingSends.length) {
          savePendingSends(nextPending);
          set({ pendingSends: nextPending });
        }
      }
      break;
    }

    case "stream_message": {
      const msgSessionId = data.session_id as string | undefined;

      const msg = data.message as Record<string, unknown>;
      if (!msg) break;

      const paneType = data.pane_type as string | undefined;
      const paneId = data.pane_id as number | string | undefined;
      const isCurrentSession = !msgSessionId || msgSessionId === get().sessionId;
      if (isCurrentSession) {
        updatePaneModeHint(set, get, paneType, paneId);
      }
      // Track per-pane watermarks; sessionLastCreatedAt derives as the
      // MIN across panes so a catchup after a WS reconnect doesn't
      // skip over a slow pane's gap just because a fast pane has
      // advanced. (See bumpWatermark for the why.)
      const serverCreatedAt = data.created_at as string | undefined;
      if (serverCreatedAt && msgSessionId) {
        const numericPane =
          typeof paneId === "number"
            ? paneId
            : typeof paneId === "string"
              ? Number.parseInt(paneId, 10)
              : null;
        const paneIdForBump = Number.isFinite(numericPane as number)
          ? (numericPane as number)
          : null;
        bumpWatermark(set, msgSessionId, paneIdForBump, serverCreatedAt);
      }
      const msgType = msg.type as string;
      const explicitTerminalCompletion = msgType === "assistant"
        && Boolean(
          msg.extra
          && typeof msg.extra === "object"
          && (msg.extra as Record<string, unknown>).terminal_turn_complete === true,
        );
      if (explicitTerminalCompletion && msgSessionId) {
        const completedPaneId = normalizePaneId(paneType, normalizeRawPaneId(paneId));
        if (completedPaneId != null) {
          // The completion marker and pane_status:null describe the same
          // boundary. Apply the marker too so a dropped clear frame cannot
          // strand a mobile session card in Working until reconnect.
          set((state) => {
            const workingPanesBySession = new Map(state.workingPanesBySession);
            const workingPanes = new Set(workingPanesBySession.get(msgSessionId) ?? []);
            workingPanes.delete(completedPaneId);
            if (workingPanes.size > 0) workingPanesBySession.set(msgSessionId, workingPanes);
            else workingPanesBySession.delete(msgSessionId);
            return {
              workingPanesBySession,
              sessions: state.sessions.map((session) => session.id === msgSessionId
                ? { ...session, isWorking: workingPanes.size > 0 }
                : session),
              ...(isCurrentSession
                ? { paneStatuses: { ...state.paneStatuses, [completedPaneId]: null } }
                : {}),
            };
          });
        }
      }
      if (msgType === "assistant") {
        const message = msg.message as Record<string, unknown>;
        const content = message?.content as Array<Record<string, unknown>>;
        if (content) {
          for (const block of content) {
            if (block.type === "text") {
              const assistantMessage: Message = {
                id: generateId(),
                role: "assistant",
                content: block.text as string,
                timestamp: new Date(),
                outputType: { type: "text" },
              };
              routeMessage(set, get, assistantMessage, msgSessionId, paneType, paneId, serverCreatedAt);
            } else if (block.type === "tool_use") {
              // Store id→name mapping so tool_result can look it up
              if (block.id && block.name) {
                toolNameMap.set(block.id as string, block.name as string);
              }
              const toolMessage: Message = {
                id: generateId(),
                role: "assistant",
                content: `Using ${block.name}: ${JSON.stringify(block.input)}`,
                timestamp: new Date(),
                outputType: {
                  type: "tool_use",
                  tool: block.name as string,
                  input: block.input,
                  toolUseId: block.id as string | undefined,
                },
              };
              routeMessage(set, get, toolMessage, msgSessionId, paneType, paneId, serverCreatedAt);
            }
          }
        }
      } else if (msgType === "user") {
        const message = msg.message as Record<string, unknown>;
        const content = message?.content as Array<Record<string, unknown>>;
        // Claude tucks AskUserQuestion's structured answer payload into
        // `tool_use_result` at the top of the user stream message (not in
        // the tool_result content block). Hoist it so the card can flip to
        // its "answered" state and persist across reloads.
        const toolUseResult = msg.tool_use_result as Record<string, unknown> | undefined;
        if (toolUseResult && content) {
          const answers = toolUseResult.answers as Record<string, string> | undefined;
          if (answers && typeof answers === "object") {
            for (const block of content) {
              if (block.type === "tool_result") {
                const toolUseId = block.tool_use_id as string | undefined;
                if (toolUseId && !toolUseId.startsWith("omp:") && toolNameMap.get(toolUseId) === "AskUserQuestion") {
                  const capturedId = toolUseId;
                  set((state) => {
                    const patch: Partial<AppState> = {};
                    if (!state.answeredQuestions.has(capturedId)) {
                      const nextMap = new Map(state.answeredQuestions);
                      nextMap.set(capturedId, answers);
                      saveAnsweredQuestions(nextMap);
                      patch.answeredQuestions = nextMap;
                    }
                    // Confirm receipt — drop any pending retry entry.
                    const trimmed = state.pendingAnswers.filter(
                      (p) => p.toolUseId !== capturedId,
                    );
                    if (trimmed.length !== state.pendingAnswers.length) {
                      savePendingAnswers(trimmed);
                      patch.pendingAnswers = trimmed;
                    }
                    return patch;
                  });
                }
              }
            }
          }
        }
        if (content) {
          for (const block of content) {
            if (block.type === "tool_result") {
              const toolUseId = block.tool_use_id as string;
              const toolResultMessage: Message = {
                id: generateId(),
                role: "assistant",
                content: block.content as string || "",
                timestamp: new Date(),
                outputType: {
                  type: "tool_result",
                  tool: parseOmpQuestionResult(block.content) ? "AskUserQuestion" : toolNameMap.get(toolUseId) || toolUseId,
                  success: !(block.is_error as boolean),
                  toolUseId,
                },
              };
              routeMessage(set, get, toolResultMessage, msgSessionId, paneType, paneId, serverCreatedAt);
            }
          }
        }
      } else if (msgType === "result") {
        const subtype = msg.subtype as string || "result";
        const resultContent = msg.result as string | undefined;
        const cost = (msg.total_cost_usd as number || 0).toFixed(4);
        const duration = msg.duration_ms;

        // Threshold for "substantial" content that shouldn't be crammed into system metadata.
        // Multi-line content or content > 150 chars is treated as actual response content.
        const isSubstantialContent = resultContent && (
          resultContent.includes("\n") ||
          resultContent.length > 150
        );

        if (isSubstantialContent) {
          // Only create an assistant message if the text wasn't already streamed
          // via an earlier "assistant" event.
          const normalizedPaneId = normalizePaneId(paneType, normalizeRawPaneId(paneId));
          // Look in the right bucket — current session uses live state,
          // background sessions use the cached snapshot.
          let existing: Message[];
          if (isCurrentSession) {
            existing = normalizedPaneId
              ? (get().paneMessages[paneKey(normalizedPaneId)] || [])
              : get().messages;
          } else if (msgSessionId) {
            const cached = get().sessionCache.get(msgSessionId);
            existing = cached
              ? (normalizedPaneId
                  ? (cached.paneMessages[paneKey(normalizedPaneId)] || [])
                  : cached.messages)
              : [];
          } else {
            existing = [];
          }
          // Check recent messages (not just last — tool calls may interleave)
          const recentSlice = existing.slice(-10);
          const alreadyStreamed = recentSlice.some(
            (m) => m.role === "assistant"
              && m.outputType?.type === "text"
              && m.content === resultContent
          );

          if (!alreadyStreamed) {
            const assistantMessage: Message = {
              id: generateId(),
              role: "assistant",
              content: resultContent,
              timestamp: new Date(),
              outputType: { type: "text" },
            };
            routeMessage(set, get, assistantMessage, msgSessionId, paneType, paneId);
          }
        }

        // Always add a brief system message with metadata
        const systemMeta = `${subtype} - Cost: $${cost}, Duration: ${duration}ms`;
        const resultMessage: Message = {
          id: generateId(),
          role: "system",
          content: systemMeta,
          timestamp: new Date(),
          outputType: { type: "system" },
        };
        routeMessage(set, get, resultMessage, msgSessionId, paneType, paneId, serverCreatedAt);
      }
      break;
    }

    case "deadloop_status": {
      const isPaused = data.is_paused as boolean;
      storeDebugLog("Deadloop status update:", isPaused ? "paused" : "running");
      set((state) => ({
        isDeadloopPaused: isPaused,
        pausedPanes: isPaused
          ? [...state.pausedPanes.filter(p => p !== PANE_ID_DEADLOOP), PANE_ID_DEADLOOP]
          : state.pausedPanes.filter(p => p !== PANE_ID_DEADLOOP),
      }));
      break;
    }

    case "pane_paused": {
      const paneId = data.pane_id as number;
      const isPaused = data.is_paused as boolean;
      storeDebugLog(`Pane ${paneId} ${isPaused ? "paused" : "resumed"}`);
      set((state) => ({
        pausedPanes: isPaused
          ? [...state.pausedPanes.filter(p => p !== paneId), paneId]
          : state.pausedPanes.filter(p => p !== paneId),
        // Legacy compat
        isDeadloopPaused: paneId === PANE_ID_DEADLOOP ? isPaused : state.isDeadloopPaused,
      }));
      break;
    }

    case "usage_limits": {
      const cliClientId = data.cli_client_id as string;
      const limits = data.limits as Record<string, unknown>;
      if (cliClientId && limits) {
        const directProvider = normalizeProvider((data as Record<string, unknown>).provider);
        const provider =
          directProvider ??
          inferUsageProvider(cliClientId, get().paneConfigs);

        // Mixed-version servers may still send retired telemetry. Ignore it
        // rather than inserting a provider card or retaining the payload.
        if (provider === "minimax" || provider === "glm") {
          break;
        }

        if (directProvider) {
          usageProviderHints.set(cliClientId, directProvider);
        }

        if (!directProvider) {
          console.warn("Usage limits missing provider; inferred provider:", provider, data);
        }

        const parsedLimits = parseUsageLimits(limits);
        set((state) => {
          const newMap = new Map(state.usageLimits);
          const existing = newMap.get(cliClientId) ?? {};
          newMap.set(cliClientId, { ...existing, [provider]: parsedLimits });
          return { usageLimits: newMap };
        });
        storeDebugLog("Usage limits updated for CLI:", cliClientId, provider, parsedLimits);
      }
      break;
    }

    default:
      storeDebugLog("Unknown message type:", data.type);
  }
}

function parseOutputType(data: Record<string, unknown> | undefined): OutputType {
  if (!data) return { type: "text" };

  switch (data.type || Object.keys(data)[0]) {
    case "text":
      return { type: "text" };
    case "code":
      return { type: "code", language: data.language as string | undefined };
    case "tool_use":
      return {
        type: "tool_use",
        tool: data.tool as string,
        input: data.input,
        toolUseId: data.tool_use_id as string | undefined,
      };
    case "tool_result":
      return { type: "tool_result", tool: data.tool as string, success: data.success as boolean };
    case "approval_request":
      return {
        type: "approval_request",
        toolCallId: data.tool_call_id as string,
        tool: data.tool as string,
        description: data.description as string,
      };
    case "system":
      return { type: "system" };
    case "error":
      return { type: "error" };
    default:
      return { type: "text" };
  }
}
