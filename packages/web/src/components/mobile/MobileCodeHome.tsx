"use client";

import Link from "next/link";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  LayoutGrid,
  ChevronRight,
  MoreHorizontal,
  Plus,
  RotateCcw,
  UserRound,
  WifiOff,
  X,
} from "lucide-react";
import {
  useStore,
  type MachineProviderStatus,
  type MachineWithProjects,
  type SessionInfo,
  type SessionPaneSummary,
  type UsageLimitsByProvider,
} from "@/lib/store";
import { installedProvidersSummary, parseMachineProviders } from "@/lib/machineChoice";
import { writeSelectedPane } from "@/lib/mobileSelectedPane";
import { compareRecentlyIdle } from "@/lib/idlePaneOrdering";
import { buildProjectList, projectStateLabel } from "@/lib/projectList";
import { parseOpenState } from "@/lib/projectOpenState";
import { paneNotRunning, parseSessionInstances, type SessionInstance } from "@/lib/projectInstances";
import { projectHostLabel } from "@/lib/tabHosts";
import { autopilotListStatus } from "@/lib/autopilot";
import {
  paneUsageLimit,
  usageLimitedLabel,
  usageLimitResetLabel,
} from "@/lib/usageLimitStatus";
import {
  daemonVersionLabel,
  isMachineBehind,
  latestSeenVersion,
  rebootActionLabelFor,
  rebootEffectNote,
  rebootLabelFor,
} from "@/lib/daemonVersion";
import { CreateInstanceModal } from "@/components/CreateInstanceModal";
import { PaneStatusDots } from "@/components/PaneStatusDots";

const API_URL = process.env.NEXT_PUBLIC_API_URL || "https://apas.mpaxos.com";
const EMPTY_USAGE_LIMITS = new Map<string, UsageLimitsByProvider>();
const NO_FORGOTTEN_PROJECTS: Record<string, number> = {};
const MOBILE_CLUSTER_STORAGE_KEY = "apas_mobile_cluster_owner";

// "machines" is a third selection rather than a screen: the home already
// switches lists, and a handful of machine rows does not warrant navigation.
export type MobileHomeView = "all" | "idle" | "machines";

interface MobileSessionSummary {
  id: string;
  cli_client_id?: string | null;
  project_id?: string | null;
  project_name?: string | null;
  hostname?: string | null;
  working_dir?: string | null;
  status: string;
  is_active?: boolean;
  is_working?: boolean;
  latest_update_at?: string | null;
  last_user_input_at?: string | null;
  latest_summary?: string | null;
  attention_count?: number;
  is_shared?: boolean;
  owner_email?: string | null;
  panes?: SessionPaneSummary[];
  /** Attached instances, one per machine, parsed from the wire. Absent from
   *  older servers and when nothing is attached. */
  instances?: SessionInstance[];
  /** The project's recorded state, "open" or "closed". Absent while nobody
   *  has recorded one and from older servers; read with `parseOpenState`. */
  open_state?: string | null;
}

interface MobileMachineProject {
  project_id: string;
  name?: string;
  path?: string;
  is_running?: boolean;
  preferred_machine_id?: string;
  /** As on a session entry; the server fills it in, never the daemon. */
  open_state?: string | null;
}

interface MobileMachineSummary {
  machine: {
    machine_id: string;
    hostname: string;
    os?: string | null;
    arch?: string | null;
    daemon_version?: string | null;
    last_seen?: string | null;
    /** Which providers the daemon can launch; absent means unknown. Read
     *  through `machineProviders`, which drops entries it cannot parse. */
    providers?: Array<{ provider: string; installed: boolean; version?: string | null; can_install: boolean }> | null;
  };
  projects?: MobileMachineProject[];
  cluster_owner_user_id?: string;
  cluster_access?: "owner" | "member";
  shared_provisioning_available?: boolean;
  local_project_registration_available?: boolean;
  /** Whether the daemon is connected now, and connected with multi-machine
   *  support: what tells a sole instance without it, which runs every
   *  untagged pane, from one that does not. */
  daemon_connected?: boolean;
  project_instances_available?: boolean;
}

interface MobileBootstrapResponse {
  sessions: MobileSessionSummary[];
  /// Already on the wire and previously discarded here — the machines list
  /// costs no extra request.
  machines?: MobileMachineSummary[];
}

const FILTERS: { key: MobileHomeView; label: string }[] = [
  { key: "all", label: "All projects" },
  { key: "idle", label: "Idle sessions" },
  { key: "machines", label: "Machines" },
];

/// A machine is connected when its daemon has reported recently. The daemon
/// heartbeats every 10s; a minute of silence is a disconnect rather than a
/// slow tick.
const MACHINE_STALE_MS = 60_000;

/// A machine's provider report, read as leniently as the pushed list reads
/// it: the bootstrap is the server's own JSON.
function machineProviders(entry: MobileMachineSummary): MachineProviderStatus[] | undefined {
  return parseMachineProviders(entry.machine.providers);
}

/// The pushed list carries the same facts under the client's own names.
function adaptMachine(entry: MachineWithProjects): MobileMachineSummary {
  return {
    machine: {
      machine_id: entry.machine.machineId,
      hostname: entry.machine.hostname,
      os: entry.machine.os,
      arch: entry.machine.arch,
      daemon_version: entry.machine.daemonVersion,
      last_seen: entry.machine.lastSeen,
      providers: entry.machine.providers?.map((status) => ({
        provider: status.provider,
        installed: status.installed,
        version: status.version,
        can_install: status.canInstall,
      })),
    },
    projects: entry.projects.map((project) => ({
      project_id: project.projectId,
      name: project.name,
      path: project.path,
      is_running: project.isRunning,
      preferred_machine_id: project.preferredMachineId,
      open_state: project.openState,
    })),
    cluster_owner_user_id: entry.clusterOwnerUserId,
    cluster_access: entry.clusterAccess,
    shared_provisioning_available: entry.sharedProvisioningAvailable,
    local_project_registration_available: entry.localProjectRegistrationAvailable ?? false,
    daemon_connected: entry.daemonConnected,
    project_instances_available: entry.projectInstancesAvailable,
  };
}

function machineConnected(machine: MobileMachineSummary): boolean {
  const lastSeen = machine.machine.last_seen;
  if (!lastSeen) return false;
  const at = Date.parse(lastSeen);
  return Number.isFinite(at) && Date.now() - at < MACHINE_STALE_MS;
}

function projectName(session: SessionInfo): string {
  const value = session.gitRemote?.split("/").pop()
    ?? session.workingDir?.replace(/\/$/, "").split("/").pop();
  return value || `Project ${(session.projectId || session.id).slice(0, 8)}`;
}

function adaptSession(session: SessionInfo): MobileSessionSummary {
  return {
    id: session.id,
    cli_client_id: session.cliClientId,
    project_id: session.projectId,
    project_name: projectName(session),
    hostname: session.hostname,
    working_dir: session.workingDir,
    status: session.status,
    is_active: session.isActive,
    is_working: session.isWorking,
    latest_update_at: session.createdAt,
    attention_count: session.panes?.filter((pane) => pane.awaiting_answer).length ?? 0,
    is_shared: session.isShared,
    owner_email: session.ownerEmail,
    panes: session.panes,
    instances: session.instances,
    open_state: session.openState,
  };
}

function timestamp(value?: string | null): number {
  const parsed = value ? Date.parse(value) : Number.NaN;
  return Number.isNaN(parsed) ? Number.NEGATIVE_INFINITY : parsed;
}

function compareSessionRecency(left: MobileSessionSummary, right: MobileSessionSummary): number {
  const leftHasUserInput = Boolean(left.last_user_input_at);
  const rightHasUserInput = Boolean(right.last_user_input_at);
  if (leftHasUserInput !== rightHasUserInput) return rightHasUserInput ? 1 : -1;
  return timestamp(right.last_user_input_at) - timestamp(left.last_user_input_at)
    || timestamp(right.latest_update_at) - timestamp(left.latest_update_at)
    || left.id.localeCompare(right.id);
}

/// A project card's badge. While something runs the project it says what its
/// agents do, also for a closed project a machine still runs. While nothing
/// runs it, it says the project's state: "Closed", also for a project the
/// server has recorded no state for, or "Not running" for a project that is
/// recorded open and that no machine runs.
function statusLabel(session: MobileSessionSummary, allPanesUsageLimited = false): string {
  if (!session.is_active) return parseOpenState(session.open_state) === "open" ? "Not running" : "Closed";
  if (session.panes?.some((pane) => pane.awaiting_answer)) return "Pending answer";
  if (session.is_working) return "Working";
  return allPanesUsageLimited ? "Usage limited" : "Idle";
}

/// Same fallback the session screen uses, so one pane reads the same in both.
function paneRowLabel(pane: SessionPaneSummary): string {
  return pane.label?.trim() || `${pane.kind === "terminal" ? "Terminal" : "Pane"} ${pane.pane_id}`;
}

/// One card per project however many machines run it: the primary host plus
/// how many more ("zoo-005 +1").
function sessionTarget(session: MobileSessionSummary): string {
  return projectHostLabel(session.instances, session.hostname || undefined).text
    || session.working_dir
    || "Unknown target";
}

function formatUpdatedAt(value?: string | null): string {
  if (!value) return "No recent activity";
  const parsed = new Date(value);
  return Number.isNaN(parsed.getTime()) ? "No recent activity" : parsed.toLocaleString();
}

export interface MobileCodeHomeProps {
  active: boolean;
  connected: boolean;
  legacySessions: SessionInfo[];
  token: string | null;
  onAccount: () => void;
  onManageMachines: () => void;
  /// Controlled by the mounted page shell so leaving this component for a
  /// conversation does not discard the list the conversation was opened from.
  selectedView?: MobileHomeView;
  onSelectedViewChange?: (view: MobileHomeView) => void;
  onOpenSession: (sessionId: string, projectName: string) => void;
  /// Reboot the daemon on a machine. Targeted by machine id: a daemon is
  /// per-machine, so no project on it identifies the right one.
  onRebootDaemon: (machineId: string, hostname: string) => void;
  /// Machines as the server last pushed them. The bootstrap document is a
  /// snapshot taken once, so a machine that changed since — most visibly one
  /// whose daemon was just restarted onto a new version — kept reading as it
  /// was until the page was reloaded by hand. The server already broadcasts
  /// this on every daemon heartbeat; this list is that broadcast.
  liveMachines?: MachineWithProjects[];
  /// Distinguishes a received empty roster from the pre-WebSocket bootstrap.
  machineListReceived: boolean;
  /// Ask for a machine list now, so the first paint does not wait for the next
  /// heartbeat.
  onRefreshMachines?: () => void;
  /// The store's `projectForgets`: how many times each project was forgotten
  /// since the page loaded, because the server reported it deleted or this
  /// account's access to it ended. The session list this screen loads over
  /// HTTP is a snapshot, and the live list simply stops naming such a
  /// project, so without this its card stayed, "Idle", until a reload.
  forgottenProjects?: Record<string, number>;
  /// Live provider availability keyed by the CLI account hosting each session.
  usageLimits?: Map<string, UsageLimitsByProvider>;
  /// The connected server's own version, so a fleet that is uniformly behind a
  /// newer deployment is still recognisable — nothing the machines report is
  /// newer than each other in that case.
  serverVersion?: string | null;
}

export function MobileCodeHome({
  active,
  connected,
  legacySessions,
  token,
  onAccount,
  onManageMachines,
  selectedView,
  onSelectedViewChange,
  onOpenSession,
  onRebootDaemon,
  serverVersion,
  liveMachines,
  machineListReceived,
  onRefreshMachines,
  forgottenProjects = NO_FORGOTTEN_PROJECTS,
  usageLimits = EMPTY_USAGE_LIMITS,
}: MobileCodeHomeProps) {
  // A tab on a named Codex login has that login's limits, which come with its
  // machine's view and not with the session's.
  const codexInstances = useStore((state) => state.codexInstances);
  const [remoteSessions, setRemoteSessions] = useState<MobileSessionSummary[] | null>(null);
  // The forget counts when the snapshot above was asked for. A project
  // forgotten since then is not in it any more, whatever it says.
  const [remoteSessionsForgets, setRemoteSessionsForgets] = useState<Record<string, number>>(NO_FORGOTTEN_PROJECTS);
  const forgottenNow = useRef(forgottenProjects);
  useEffect(() => { forgottenNow.current = forgottenProjects; }, [forgottenProjects]);
  const [localView, setLocalView] = useState<MobileHomeView>("all");
  const filter = selectedView ?? localView;
  const selectView = (nextView: MobileHomeView) => {
    if (selectedView === undefined) setLocalView(nextView);
    onSelectedViewChange?.(nextView);
  };
  const [bootstrapMachines, setBootstrapMachines] = useState<MobileMachineSummary[]>([]);
  const [machineRebootTarget, setMachineRebootTarget] =
    useState<{ id: string; hostname: string; behind: boolean } | null>(null);
  const [loadError, setLoadError] = useState<string | null>(null);
  // Live when the server has pushed a list, the bootstrap snapshot until then.
  // Falling back matters on a cold open: the first heartbeat can be ten seconds
  // out, and an empty machines tab reads as "no machines" rather than "not yet".
  const machines = useMemo(
    () =>
      machineListReceived
        ? (liveMachines ?? []).map(adaptMachine)
        : bootstrapMachines,
    [liveMachines, machineListReceived, bootstrapMachines],
  );
  // Both sources: the server catches a fleet that is uniformly behind a newer
  // deployment, the machines catch a rollout part-way through the cluster.
  const latestVersion = useMemo(
    () =>
      latestSeenVersion([
        serverVersion,
        ...machines.map((entry) => entry.machine.daemon_version),
      ]),
    [serverVersion, machines],
  );
  const [newTaskOpen, setNewTaskOpen] = useState(false);
  const [createProjectOpen, setCreateProjectOpen] = useState(false);
  const [actionsOpen, setActionsOpen] = useState(false);
  const actionsButtonRef = useRef<HTMLButtonElement>(null);
  const firstActionRef = useRef<HTMLButtonElement>(null);
  const [selectedClusterOwner, setSelectedClusterOwner] = useState(() =>
    typeof window === "undefined" ? "" : localStorage.getItem(MOBILE_CLUSTER_STORAGE_KEY) || "",
  );
  const [availabilityNow, setAvailabilityNow] = useState(() => Date.now());
  const clusterOptions = useMemo(() => {
    const options = new Map<string, "owner" | "member">();
    for (const entry of machines) {
      const id = entry.cluster_owner_user_id || "owned";
      options.set(id, entry.cluster_access || "owner");
    }
    return Array.from(options, ([id, access]) => ({ id, access }));
  }, [machines]);
  useEffect(() => {
    if (clusterOptions.length > 0 && (!selectedClusterOwner || !clusterOptions.some((option) => option.id === selectedClusterOwner))) {
      setSelectedClusterOwner(clusterOptions.find((option) => option.access === "owner")?.id || clusterOptions[0]?.id || "");
    }
  }, [clusterOptions, selectedClusterOwner]);
  useEffect(() => {
    if (selectedClusterOwner) localStorage.setItem(MOBILE_CLUSTER_STORAGE_KEY, selectedClusterOwner);
  }, [selectedClusterOwner]);
  const selectedClusterAccess = clusterOptions.find((option) => option.id === selectedClusterOwner)?.access;
  const visibleMachines = useMemo(
    () => machines.filter((entry) => (entry.cluster_owner_user_id || "owned") === selectedClusterOwner),
    [machines, selectedClusterOwner],
  );
  const registeredInventory = useMemo<MachineWithProjects[]>(
    () => machines.map((entry) => ({
      machine: {
        machineId: entry.machine.machine_id,
        hostname: entry.machine.hostname,
        os: entry.machine.os ?? "",
        arch: entry.machine.arch ?? "",
        daemonVersion: entry.machine.daemon_version ?? undefined,
        lastSeen: entry.machine.last_seen ?? undefined,
        providers: machineProviders(entry),
      },
      projects: (entry.projects ?? []).map((project) => ({
        projectId: project.project_id,
        name: project.name,
        path: project.path ?? "",
        isRunning: project.is_running === true,
        preferredMachineId: project.preferred_machine_id,
        openState: parseOpenState(project.open_state),
      })),
      clusterOwnerUserId: entry.cluster_owner_user_id,
      clusterAccess: entry.cluster_access,
      sharedProvisioningAvailable: entry.shared_provisioning_available,
      localProjectRegistrationAvailable: entry.local_project_registration_available,
      daemonConnected: entry.daemon_connected,
      projectInstancesAvailable: entry.project_instances_available,
    })),
    [machines],
  );

  useEffect(() => {
    const timer = window.setInterval(() => setAvailabilityNow(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    if (!actionsOpen) return;
    firstActionRef.current?.focus();
    const closeOnEscape = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      setActionsOpen(false);
      actionsButtonRef.current?.focus();
    };
    document.addEventListener("keydown", closeOnEscape);
    return () => document.removeEventListener("keydown", closeOnEscape);
  }, [actionsOpen]);

  const refresh = useCallback(async (signal?: AbortSignal) => {
    if (!active || !token) return;
    // Taken before the request: a project forgotten while it is under way
    // may still be in its answer.
    const forgetsAtRequest = forgottenNow.current;
    try {
      const response = await fetch(`${API_URL}/mobile/v1/bootstrap`, {
        headers: { Authorization: `Bearer ${token}` },
        signal,
      });
      if (!response.ok) throw new Error(`Request failed (${response.status})`);
      const bootstrap = await response.json() as MobileBootstrapResponse;
      setRemoteSessions(Array.isArray(bootstrap.sessions)
        ? bootstrap.sessions.map((session) => ({
          ...session,
          instances: parseSessionInstances((session as { instances?: unknown }).instances),
        }))
        : []);
      setRemoteSessionsForgets(forgetsAtRequest);
      setBootstrapMachines(Array.isArray(bootstrap.machines) ? bootstrap.machines : []);
      setLoadError(null);
    } catch (error) {
      if (signal?.aborted) return;
      setLoadError(error instanceof Error ? error.message : "Could not refresh coding sessions");
    }
  }, [active, token]);

  useEffect(() => {
    const controller = new AbortController();
    void refresh(controller.signal);
    return () => controller.abort();
  }, [refresh, connected]);

  useEffect(() => {
    if (!active || filter !== "machines") return;
    onRefreshMachines?.();
  }, [active, filter, onRefreshMachines]);

  const sessions = useMemo(() => {
    const legacyById = new Map(legacySessions.map((session) => [session.id, session]));
    if (!remoteSessions) return legacySessions.map(adaptSession);
    const remoteIds = new Set(remoteSessions.map((session) => session.id));
    // A project the store forgot after this snapshot was asked for is gone
    // (deleted, or no longer this account's to see). Only the live list can
    // bring it back, as when a machine recreates a deleted project.
    const forgotten = (session: MobileSessionSummary) => {
      const projectId = session.project_id || session.id;
      return (forgottenProjects[projectId] ?? 0) > (remoteSessionsForgets[projectId] ?? 0);
    };
    return [...remoteSessions.flatMap((session): MobileSessionSummary[] => {
      const live = legacyById.get(session.id);
      if (!live) return forgotten(session) ? [] : [session];
      return [{
        ...session,
        status: live.status || session.status,
        is_active: live.isActive ?? session.is_active,
        // Once the WebSocket inventory has this session it is the live
        // authority. Do not preserve a stale REST `true` merely because an
        // older/mixed-version inventory omitted isWorking.
        is_working: Boolean(live.isWorking),
        cli_client_id: live.cliClientId ?? session.cli_client_id,
        hostname: live.hostname ?? session.hostname,
        working_dir: live.workingDir ?? session.working_dir,
        panes: live.panes ?? session.panes,
        // The live list says which instances are attached now, including
        // none; a bootstrap snapshot only stands in until it arrives.
        instances: live.instances,
        // Likewise the state: absent in the live list means nobody has
        // recorded one, whatever an earlier snapshot said.
        open_state: live.openState,
      }];
    }), ...legacySessions.filter((session) => !remoteIds.has(session.id)).map(adaptSession)];
  }, [forgottenProjects, legacySessions, remoteSessions, remoteSessionsForgets]);

  const registeredProjects = useMemo(() => {
    const sessionProjectIds = new Set([
      ...sessions.map((session) => session.project_id || session.id),
      ...legacySessions.map((session) => session.projectId || session.id),
    ]);
    return buildProjectList([], [], registeredInventory)
      .filter((project) => project.sessionId === null && !sessionProjectIds.has(project.projectId));
  }, [registeredInventory, sessions, legacySessions]);

  const filteredSessions = useMemo(
    () => filter === "all" ? [...sessions].sort(compareSessionRecency) : [],
    [filter, sessions],
  );
  /// One row per idle agent, not per project: a project with one busy pane
  /// counts as working, which hid every idle pane inside it — exactly the panes
  /// waiting for someone. A session reporting no pane detail contributes
  /// nothing, since an older server omits the field and "unknown" must not read
  /// as "idle".
  const waitingPanes = useMemo(
    () => sessions
      // A stopped project's agents are not idle, they are not running. Listing
      // them would bury the ones actually waiting.
      .filter((session) => session.is_active)
      .flatMap((session) =>
        (session.panes ?? [])
          // Nor are a stopped machine's, while another machine keeps the
          // project active.
          .filter((pane) => !pane.is_working && !paneNotRunning(pane, session.instances, registeredInventory))
          .map((pane) => ({
            session,
            pane,
            awaitingAnswer: pane.awaiting_answer === true,
            usageLimit: paneUsageLimit(
              { cliClientId: session.cli_client_id ?? undefined },
              pane,
              usageLimits,
              availabilityNow,
              codexInstances,
            ),
            autopilot: autopilotListStatus(pane.autopilot),
          })),
      ),
    [availabilityNow, codexInstances, registeredInventory, sessions, usageLimits],
  );
  const pendingPanes = useMemo(
    () => waitingPanes.filter((entry) => entry.awaitingAnswer),
    [waitingPanes],
  );
  // A tab on autopilot that waits for its next iteration, or holds, is not
  // waiting for its user, so it is not an idle tab. A paused or ended
  // autopilot does need someone: it stays among the idle tabs, with why.
  const autopilotPanes = useMemo(
    () => waitingPanes
      .filter((entry) => !entry.awaitingAnswer && entry.autopilot?.kind === "on")
      .sort(compareRecentlyIdle),
    [waitingPanes],
  );
  const idlePanes = useMemo(
    () => waitingPanes
      .filter((entry) => !entry.awaitingAnswer && !entry.usageLimit && entry.autopilot?.kind !== "on")
      .sort(compareRecentlyIdle),
    [waitingPanes],
  );
  const limitedPanes = useMemo(
    () => waitingPanes
      .filter((entry) => !entry.awaitingAnswer && entry.usageLimit && entry.autopilot?.kind !== "on")
      .sort(compareRecentlyIdle),
    [waitingPanes],
  );
  const fullyLimitedSessionIds = useMemo(
    () => new Set(
      sessions
        .filter((session) =>
          session.is_active
          && !session.is_working
          && (session.panes?.length ?? 0) > 0
          && session.panes?.every((pane) =>
            !pane.is_working
            && !pane.awaiting_answer
            && paneUsageLimit(
              { cliClientId: session.cli_client_id ?? undefined },
              pane,
              usageLimits,
              availabilityNow,
              codexInstances,
            ) !== null
          )
        )
        .map((session) => session.id),
    ),
    [availabilityNow, codexInstances, sessions, usageLimits],
  );
  const renderWaitingPane = ({
    session,
    pane,
    awaitingAnswer,
    usageLimit,
    autopilot,
  }: (typeof waitingPanes)[number]) => {
    const name = session.project_name || "Coding session";
    const onAutopilot = !awaitingAnswer && autopilot?.kind === "on";
    const resetLabel = !awaitingAnswer && !onAutopilot && usageLimit
      ? usageLimitResetLabel(usageLimit, availabilityNow)
      : null;
    // What the autopilot is doing, or why it paused or ended. A question
    // keeps precedence: the row then says only that an answer is pending.
    const autopilotLabel = awaitingAnswer ? null : autopilot?.text ?? null;
    return (
      <button
        key={`${session.id}:${pane.pane_id}`}
        type="button"
        aria-label={`Open ${paneRowLabel(pane)} in ${name}`}
        onClick={() => {
          // The session screen reads this on entry, so the row lands on the
          // agent it names rather than the last one used in that project.
          writeSelectedPane(session.id, pane.pane_id);
          onOpenSession(session.id, name);
        }}
        className="w-full rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left shadow-sm transition hover:border-[#bdbdc9] active:opacity-75 dark:border-[#383842] dark:bg-[#1b1b21] dark:hover:border-[#50505c]"
      >
        {/* Project first, then the agent: the project is what places the row,
            and both matter, so neither is demoted to the muted line. The host
            stays there instead. */}
        <div className="flex items-center justify-between gap-2.5">
          <span className="flex min-w-0 flex-1 items-baseline gap-1.5 truncate text-base">
            <span className="shrink-0 truncate font-bold">{name}</span>
            <span aria-hidden="true" className="shrink-0 text-[#aaaab6] dark:text-[#686873]">/</span>
            <span className="min-w-0 truncate font-bold text-[#6d5efc]">{paneRowLabel(pane)}</span>
          </span>
          <span className={`max-w-[58%] shrink-0 rounded-full px-2.5 py-1 text-right text-[0.7rem] font-bold leading-tight ${
            awaitingAnswer
              ? "bg-amber-100 text-amber-800 dark:bg-amber-950/60 dark:text-amber-200"
              : onAutopilot
              ? "bg-[#eeecff] text-[#5b4de0] dark:bg-[#292452] dark:text-[#c8c1ff]"
              : usageLimit
              ? "bg-red-100 text-red-700 dark:bg-red-950/60 dark:text-red-300"
              : "bg-[#efeff5] text-[#686873] dark:bg-[#25252d] dark:text-[#aaaab6]"
          }`}>
            {awaitingAnswer ? "Pending answer" : onAutopilot ? "On autopilot" : usageLimit ? usageLimitedLabel(usageLimit) : "Idle"}
          </span>
        </div>
        <p className="mt-2 truncate text-sm text-[#686873] dark:text-[#aaaab6]">
          {[pane.hostname || sessionTarget(session), resetLabel].filter(Boolean).join(" · ")}
        </p>
        {/* On a line of its own that wraps: beside the host on one truncated
            line, a phone would cut the reason short. */}
        {autopilotLabel && (
          <p className="mt-1 break-words text-sm text-[#686873] dark:text-[#aaaab6]">{autopilotLabel}</p>
        )}
      </button>
    );
  };

  const activeSessions = useMemo(
    () => sessions.filter((session) => session.is_active).sort(compareSessionRecency),
    [sessions],
  );

  return (
    <section
      aria-label="Mobile coding sessions"
      className="flex h-full min-h-0 w-full flex-col overflow-hidden bg-[#f7f7fa] text-[#18181b] dark:bg-[#111115] dark:text-[#f7f7fa]"
    >
      {!connected && (
        <div className="flex items-center gap-2 border-b border-amber-200 bg-amber-50 px-4 py-2 text-xs font-medium text-amber-800 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
          <WifiOff className="h-4 w-4" /> Offline · session actions are unavailable
        </div>
      )}

      <div className="flex items-start justify-between gap-3 px-4 pt-4">
        <div className="min-w-0 flex-1">
          <h1 className="text-[1.35rem] font-extrabold tracking-tight">Coding sessions</h1>
          <p className="mt-0.5 text-sm text-[#686873] dark:text-[#aaaab6]">Active work and recent outcomes</p>
        </div>
        <Link href="/code/apps" aria-label="Apps" className="inline-flex min-h-11 shrink-0 items-center gap-1.5 rounded-xl border border-[#dddde5] bg-white px-3 text-sm font-semibold shadow-sm dark:border-[#303039] dark:bg-[#1b1b21]">
          <LayoutGrid aria-hidden="true" className="h-4 w-4 text-indigo-600 dark:text-indigo-300" /> Apps
        </Link>
        <div className="relative shrink-0">
          <button
            ref={actionsButtonRef}
            type="button"
            aria-label="More options"
            aria-haspopup="menu"
            aria-expanded={actionsOpen}
            aria-controls="mobile-session-actions"
            onClick={() => setActionsOpen((open) => !open)}
            className="relative z-30 inline-flex h-11 w-11 items-center justify-center rounded-xl border border-[#dddde5] bg-white text-[#4c4c56] shadow-sm hover:bg-[#efeff5] dark:border-[#303039] dark:bg-[#1b1b21] dark:text-[#d7d7df] dark:hover:bg-[#25252d]"
          >
            <MoreHorizontal className="h-5 w-5" />
          </button>
          {actionsOpen && (
            <>
              <div
                aria-hidden="true"
                className="fixed inset-0 z-20"
                onClick={() => setActionsOpen(false)}
              />
              <div
                id="mobile-session-actions"
                role="menu"
                aria-label="Session options"
                className="absolute right-0 top-12 z-30 w-48 overflow-hidden rounded-xl border border-[#dddde5] bg-white p-1.5 shadow-xl dark:border-[#303039] dark:bg-[#1b1b21]"
              >
                <button
                  ref={firstActionRef}
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setActionsOpen(false);
                    onAccount();
                  }}
                  className="flex min-h-11 w-full items-center gap-3 rounded-lg px-3 text-left text-sm font-semibold hover:bg-[#efeff5] dark:hover:bg-[#25252d]"
                >
                  <UserRound className="h-4 w-4 text-[#686873] dark:text-[#aaaab6]" />
                  Account
                </button>
                <button
                  type="button"
                  role="menuitem"
                  onClick={() => {
                    setActionsOpen(false);
                    setNewTaskOpen(true);
                  }}
                  className="flex min-h-11 w-full items-center gap-3 rounded-lg px-3 text-left text-sm font-semibold hover:bg-[#efeff5] dark:hover:bg-[#25252d]"
                >
                  <Plus className="h-4 w-4 text-[#6d5efc]" />
                  New task
                </button>
                <button
                  type="button"
                  role="menuitem"
                  aria-label="New project"
                  onClick={() => {
                    setActionsOpen(false);
                    setCreateProjectOpen(true);
                  }}
                  className="flex min-h-11 w-full items-center gap-3 rounded-lg px-3 text-left text-sm font-semibold hover:bg-[#efeff5] dark:hover:bg-[#25252d]"
                >
                  <Plus className="h-4 w-4 text-emerald-600 dark:text-emerald-400" />
                  New project
                </button>
              </div>
            </>
          )}
        </div>
      </div>
      <div className="no-scrollbar flex shrink-0 gap-2 overflow-x-auto px-4 pt-3.5 pb-1">
        {FILTERS.map((item) => {
          const selected = filter === item.key;
          return (
            <button
              key={item.key}
              type="button"
              aria-pressed={selected}
              onClick={() => selectView(item.key)}
              className={`shrink-0 rounded-full px-3.5 py-2 text-sm font-semibold ${
                selected
                  ? "bg-[#6d5efc] text-white"
                  : "bg-[#efeff5] text-[#18181b] hover:bg-[#e4e4ec] dark:bg-[#25252d] dark:text-[#f7f7fa] dark:hover:bg-[#303039]"
              }`}
            >
              {item.label}
            </button>
          );
        })}
      </div>

      {loadError && sessions.length > 0 && (
        <div className="mx-4 mt-2 flex items-center gap-2 rounded-xl border border-amber-200 bg-amber-50 px-3 py-2 text-xs text-amber-800 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200">
          <AlertTriangle className="h-4 w-4 shrink-0" /> Showing the last session list; refresh will retry automatically.
        </div>
      )}

      <div className="min-h-0 flex-1 overflow-y-auto px-4 py-3">
        {filter === "machines" ? (
          visibleMachines.length > 0 ? (
            <div className="space-y-2.5">
              {clusterOptions.length > 1 && (
                <select aria-label="Mobile selected cluster" value={selectedClusterOwner} onChange={(event) => {
                  setSelectedClusterOwner(event.target.value);
                  localStorage.setItem(MOBILE_CLUSTER_STORAGE_KEY, event.target.value);
                }} className="w-full rounded-xl border border-[#dedee7] bg-white px-3 py-2.5 text-sm font-semibold dark:border-[#383842] dark:bg-[#1b1b21]">
                  {clusterOptions.map((option) => <option key={option.id} value={option.id}>{option.access === "owner" ? "My cluster" : `Shared cluster · ${option.id.slice(0, 8)}`}</option>)}
                </select>
              )}
              {selectedClusterAccess === "member" && (
                <div className="rounded-xl border border-amber-300 bg-amber-50 p-3 text-xs text-amber-900 dark:border-amber-700 dark:bg-amber-950/30 dark:text-amber-100">
                  Shared projects run on the owner&apos;s machines. The owner can access files, processes, terminal output, and credentials exposed to them.
                </div>
              )}
              {visibleMachines.map((entry) => {
                const hostname = entry.machine.hostname || "Unknown machine";
                const connected = machineConnected(entry);
                const running = (entry.projects ?? []).filter((project) => project.is_running).length;
                const behind = isMachineBehind(entry.machine.daemon_version, latestVersion);
                return (
                  <div
                    key={entry.machine.machine_id}
                    className="rounded-2xl border border-[#dedee7] bg-white p-3.5 shadow-sm dark:border-[#383842] dark:bg-[#1b1b21]"
                  >
                    <div className="flex items-center justify-between gap-2.5">
                      <span className="min-w-0 flex-1 truncate text-base font-bold">{hostname}</span>
                      <span className={`shrink-0 rounded-full px-2.5 py-1 text-[0.7rem] font-bold ${
                        connected
                          ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300"
                          : "bg-red-100 text-red-700 dark:bg-red-950/60 dark:text-red-300"
                      }`}>
                        {connected ? "Connected" : "Offline"}
                      </span>
                    </div>
                    <p className="mt-2 truncate text-sm text-[#686873] dark:text-[#aaaab6]">
                      {[entry.machine.os, entry.machine.arch].filter(Boolean).join("/") || "Unknown platform"}
                      {" · "}
                      {running === 1 ? "1 project running" : `${running} projects running`}
                      {" · "}
                      {daemonVersionLabel(entry.machine.daemon_version)}
                    </p>
                    {(() => {
                      const installed = installedProvidersSummary(machineProviders(entry));
                      return installed && (
                        <p className="mt-1 truncate text-xs text-[#686873] dark:text-[#aaaab6]" title={installed.title}>{installed.text}</p>
                      );
                    })()}
                    {entry.cluster_access !== "member" && <div className="mt-2.5 flex items-center justify-end">
                      <button
                        type="button"
                        aria-label={rebootActionLabelFor(behind, hostname)}
                        onClick={() =>
                          setMachineRebootTarget({ id: entry.machine.machine_id, hostname, behind })
                        }
                        className="inline-flex items-center gap-1.5 rounded-xl border border-[#dedee7] px-3 py-2 text-sm font-semibold active:opacity-60 dark:border-[#383842]"
                      >
                        <RotateCcw className="h-4 w-4" /> {rebootLabelFor(behind)}
                      </button>
                    </div>}
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="flex h-full min-h-52 flex-col items-center justify-center px-5 text-center">
              <div className="mb-3 rounded-2xl bg-[#efeff5] p-3 dark:bg-[#25252d]">
                <AlertTriangle className="h-6 w-6 text-[#686873] dark:text-[#aaaab6]" />
              </div>
              <h2 className="text-lg font-extrabold">No machines yet</h2>
              <p className="mt-1.5 max-w-sm text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
                Run `apas daemon` on a machine and it will appear here.
              </p>
            </div>
          )
        ) : filter === "idle" ? (
          pendingPanes.length > 0 || idlePanes.length > 0 || limitedPanes.length > 0 || autopilotPanes.length > 0 ? (
            <>
              {pendingPanes.length > 0 && (
                <section aria-labelledby="mobile-pending-answer-heading">
                  <h2 id="mobile-pending-answer-heading" className="mb-2.5 text-sm font-extrabold uppercase tracking-wide text-amber-700 dark:text-amber-300">
                    Pending answer
                  </h2>
                  <div className="space-y-2.5">
                    {pendingPanes.map(renderWaitingPane)}
                  </div>
                </section>
              )}
              {idlePanes.length > 0 && (
                <div className={`space-y-2.5 ${pendingPanes.length > 0 ? "mt-5 border-t border-[#dedee7] pt-4 dark:border-[#383842]" : ""}`}>
                  {idlePanes.map(renderWaitingPane)}
                </div>
              )}
              {autopilotPanes.length > 0 && (
                <section
                  aria-labelledby="mobile-on-autopilot-heading"
                  className={pendingPanes.length > 0 || idlePanes.length > 0 ? "mt-5 border-t border-[#dedee7] pt-4 dark:border-[#383842]" : ""}
                >
                  <h2
                    id="mobile-on-autopilot-heading"
                    className="mb-2.5 text-sm font-extrabold uppercase tracking-wide text-[#5b4de0] dark:text-[#c8c1ff]"
                  >
                    On autopilot
                  </h2>
                  <div className="space-y-2.5">
                    {autopilotPanes.map(renderWaitingPane)}
                  </div>
                </section>
              )}
              {limitedPanes.length > 0 && (
                <section
                  aria-labelledby="mobile-usage-limited-heading"
                  className={pendingPanes.length > 0 || idlePanes.length > 0 || autopilotPanes.length > 0 ? "mt-5 border-t border-[#dedee7] pt-4 dark:border-[#383842]" : ""}
                >
                  <h2
                    id="mobile-usage-limited-heading"
                    className="mb-2.5 text-sm font-extrabold uppercase tracking-wide text-[#686873] dark:text-[#aaaab6]"
                  >
                    Usage limited
                  </h2>
                  <div className="space-y-2.5">
                    {limitedPanes.map(renderWaitingPane)}
                  </div>
                </section>
              )}
            </>
          ) : (
            <div className="flex h-full min-h-52 flex-col items-center justify-center px-5 text-center">
              <div className="mb-3 rounded-2xl bg-[#efeff5] p-3 dark:bg-[#25252d]">
                <AlertTriangle className="h-6 w-6 text-[#686873] dark:text-[#aaaab6]" />
              </div>
              <h2 className="text-lg font-extrabold">No idle sessions</h2>
              <p className="mt-1.5 max-w-sm text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
                {sessions.length
                  ? "Every available agent that reported in is currently working."
                  : "Start APAS in a project, then follow its coding activity here."}
              </p>
            </div>
          )
        ) : filteredSessions.length > 0 || registeredProjects.length > 0 ? (
          <div className="space-y-2.5">
            {filteredSessions.map((session) => {
              const name = session.project_name || "Coding session";
              const attention = session.attention_count ?? 0;
              return (
                <button
                  key={session.id}
                  type="button"
                  aria-label={`Open ${name}`}
                  onClick={() => onOpenSession(session.id, name)}
                  className="w-full rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left shadow-sm transition hover:border-[#bdbdc9] active:opacity-75 dark:border-[#383842] dark:bg-[#1b1b21] dark:hover:border-[#50505c]"
                >
                  <div className="flex items-center justify-between gap-2.5">
                    <span className="min-w-0 flex-1 truncate text-base font-bold">{name}</span>
                    <span className={`shrink-0 rounded-full px-2.5 py-1 text-[0.7rem] font-bold ${
                      session.panes?.some((pane) => pane.awaiting_answer)
                        ? "bg-amber-100 text-amber-800 dark:bg-amber-950/60 dark:text-amber-200"
                        : session.is_working
                        ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300"
                        : session.is_active || parseOpenState(session.open_state) !== "open"
                          // Idle, or closed: neither needs anyone.
                          ? "bg-[#efeff5] text-[#686873] dark:bg-[#25252d] dark:text-[#aaaab6]"
                          // Recorded open, and no machine runs it.
                          : "bg-red-100 text-red-700 dark:bg-red-950/60 dark:text-red-300"
                    }`}>
                      {statusLabel(session, fullyLimitedSessionIds.has(session.id))}
                    </span>
                  </div>
                  <div className="mt-2 flex flex-wrap items-center gap-x-2 gap-y-1">
                    <span className="min-w-0 truncate text-sm text-[#686873] dark:text-[#aaaab6]">{sessionTarget(session)}</span>
                    <PaneStatusDots panes={session.panes} isActive={session.is_active === true} instances={session.instances} machines={registeredInventory} />
                  </div>
                  {session.latest_summary && <p className="mt-2 line-clamp-2 text-sm leading-5">{session.latest_summary}</p>}
                  <div className="mt-2.5 flex items-center justify-between gap-2.5">
                    <span className="min-w-0 flex-1 truncate text-xs text-[#686873] dark:text-[#aaaab6]">{formatUpdatedAt(session.latest_update_at)}</span>
                    {attention > 0 && (
                      <span className="shrink-0 rounded-full bg-amber-100 px-2.5 py-1 text-[0.7rem] font-bold text-amber-800 dark:bg-amber-950/60 dark:text-amber-200">
                        {attention} attention
                      </span>
                    )}
                  </div>
                </button>
              );
            })}
            {registeredProjects.map((project) => (
              <article
                key={project.projectId}
                aria-label={`Registered project ${project.name}`}
                className="rounded-2xl border border-[#dedee7] bg-white p-3.5 shadow-sm dark:border-[#383842] dark:bg-[#1b1b21]"
              >
                <div className="flex items-center justify-between gap-2.5">
                  <span className="min-w-0 flex-1 truncate text-base font-bold">{project.name}</span>
                  <span className={`shrink-0 rounded-full px-2.5 py-1 text-[0.7rem] font-bold ${
                    project.openState === "open"
                      ? "bg-emerald-100 text-emerald-700 dark:bg-emerald-950/60 dark:text-emerald-300"
                      : "bg-[#efeff5] text-[#686873] dark:bg-[#25252d] dark:text-[#aaaab6]"
                  }`}>
                    {projectStateLabel(project)}
                  </span>
                </div>
                <p className="mt-2 truncate text-sm text-[#686873] dark:text-[#aaaab6]">{project.hostname}</p>
                <p className="mt-1 break-all text-sm text-[#686873] dark:text-[#aaaab6]">{project.workingDir}</p>
                <a
                  href={project.machinesHref}
                  aria-label={`View ${project.name} on Machines`}
                  className="mt-2.5 inline-flex min-h-11 items-center gap-1 rounded-xl px-2 text-sm font-semibold text-[#6d5efc] hover:underline focus-visible:outline focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[#6d5efc]"
                >
                  View on Machines <ChevronRight aria-hidden="true" className="h-4 w-4" />
                </a>
              </article>
            ))}
          </div>
        ) : (
          <div className="flex h-full min-h-52 flex-col items-center justify-center px-5 text-center">
            <div className="mb-3 rounded-2xl bg-[#efeff5] p-3 dark:bg-[#25252d]">
              <AlertTriangle className="h-6 w-6 text-[#686873] dark:text-[#aaaab6]" />
            </div>
            <h2 className="text-lg font-extrabold">No coding sessions yet</h2>
            <p className="mt-1.5 max-w-sm text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
              Start APAS in a project, then follow its coding activity here.
            </p>
            <button
              type="button"
              onClick={() => setNewTaskOpen(true)}
              className="mt-4 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white hover:bg-[#5547dc]"
            >
              Start a task
            </button>
          </div>
        )}
      </div>

      {machineRebootTarget && (
        <div className="fixed inset-0 z-[90] flex items-end bg-black/45" onClick={() => setMachineRebootTarget(null)}>
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="mobile-machine-reboot-title"
            className="w-full rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]"
            onClick={(event) => event.stopPropagation()}
          >
            <h2 id="mobile-machine-reboot-title" className="text-lg font-extrabold">
              {`${rebootActionLabelFor(machineRebootTarget.behind, machineRebootTarget.hostname)}?`}
            </h2>
            <p className="mt-1.5 text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
              {machineRebootTarget.behind
                ? "This machine is behind, so the reboot updates it first."
                : "It updates to the latest version if one is available."}
              {" "}
              {rebootEffectNote(machineRebootTarget.hostname)}
            </p>
            <div className="mt-4 flex gap-2.5">
              <button
                type="button"
                onClick={() => setMachineRebootTarget(null)}
                className="flex-1 rounded-xl border border-[#dedee7] px-4 py-2.5 text-sm font-bold dark:border-[#383842]"
              >
                Cancel
              </button>
              <button
                type="button"
                onClick={() => {
                  onRebootDaemon(machineRebootTarget.id, machineRebootTarget.hostname);
                  setMachineRebootTarget(null);
                }}
                className="flex-1 rounded-xl bg-[#6d5efc] px-4 py-2.5 text-sm font-bold text-white hover:bg-[#5547dc]"
              >
                {rebootLabelFor(machineRebootTarget.behind)}
              </button>
            </div>
          </div>
        </div>
      )}

      {newTaskOpen && (
        <div className="fixed inset-0 z-[90] flex items-end bg-black/45" onClick={() => setNewTaskOpen(false)}>
          <div
            role="dialog"
            aria-modal="true"
            aria-labelledby="mobile-new-task-title"
            className="max-h-[82dvh] w-full overflow-y-auto rounded-t-[1.4rem] border-t border-[#dedee7] bg-[#f7f7fa] p-4 pb-[max(1rem,env(safe-area-inset-bottom))] shadow-2xl dark:border-[#383842] dark:bg-[#111115]"
            onClick={(event) => event.stopPropagation()}
          >
            <div className="flex items-start justify-between gap-3">
              <div>
                <h2 id="mobile-new-task-title" className="text-xl font-extrabold">Start coding work</h2>
                <p className="mt-1 text-sm leading-5 text-[#686873] dark:text-[#aaaab6]">
                  Choose a running project, then use its + control to create the coding pane.
                </p>
              </div>
              <button type="button" aria-label="Close new task" onClick={() => setNewTaskOpen(false)} className="rounded-lg p-2 hover:bg-[#efeff5] dark:hover:bg-[#25252d]">
                <X className="h-5 w-5" />
              </button>
            </div>
            <div className="mt-4 space-y-2">
              {activeSessions.map((session) => {
                const name = session.project_name || "Coding session";
                return (
                  <button
                    key={session.id}
                    type="button"
                    onClick={() => onOpenSession(session.id, name)}
                    className="flex w-full items-center justify-between gap-3 rounded-2xl border border-[#dedee7] bg-white p-3.5 text-left dark:border-[#383842] dark:bg-[#1b1b21]"
                  >
                    <span className="min-w-0">
                      <span className="block truncate font-bold">{name}</span>
                      <span className="mt-0.5 block truncate text-xs text-[#686873] dark:text-[#aaaab6]">{sessionTarget(session)}</span>
                    </span>
                    <ChevronRight className="h-5 w-5 shrink-0 text-[#6d5efc]" />
                  </button>
                );
              })}
              {activeSessions.length === 0 && (
                <div className="rounded-2xl border border-[#dedee7] bg-white p-4 text-sm text-[#686873] dark:border-[#383842] dark:bg-[#1b1b21] dark:text-[#aaaab6]">
                  No project is running. Open one from its project screen or from Machines first.
                </div>
              )}
            </div>
            <button
              type="button"
              onClick={() => {
                if (selectedClusterOwner) localStorage.setItem(MOBILE_CLUSTER_STORAGE_KEY, selectedClusterOwner);
                onManageMachines();
              }}
              className="mt-4 w-full rounded-xl border border-[#dedee7] bg-white px-4 py-3 text-sm font-bold dark:border-[#383842] dark:bg-[#1b1b21]"
            >
              Manage machines and projects
            </button>
          </div>
        </div>
      )}
      <CreateInstanceModal
        open={createProjectOpen}
        onClose={() => setCreateProjectOpen(false)}
        clusterOwnerUserId={selectedClusterOwner && selectedClusterOwner !== "owned" ? selectedClusterOwner : undefined}
        machineOptions={machines.map((entry) => ({
          machine: {
            machineId: entry.machine.machine_id,
            hostname: entry.machine.hostname,
            os: entry.machine.os ?? "",
            arch: entry.machine.arch ?? "",
          },
          projects: [],
          clusterOwnerUserId: entry.cluster_owner_user_id,
          clusterAccess: entry.cluster_access ?? "owner",
          sharedProvisioningAvailable: entry.shared_provisioning_available ?? false,
          localProjectRegistrationAvailable: entry.local_project_registration_available ?? false,
        }))}
      />
    </section>
  );
}
