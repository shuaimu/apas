"use client";

import { useStore } from "@/lib/store";
import { ThemePicker } from "@/components/ThemePicker";
import { PaneStatusDots } from "@/components/PaneStatusDots";
import { LayoutGrid, FolderOpen, RefreshCw, Share2, Users, X, Crown, Trash2, ChevronLeft, ChevronDown, ChevronRight, BarChart3, Server, Plus, LogOut, ArrowRightLeft, MoreHorizontal, GripVertical } from "lucide-react";
import { CreateInstanceModal } from "./CreateInstanceModal";
import Link from "next/link";
import { useMemo, useRef, useState, useEffect, type DragEvent, type KeyboardEvent } from "react";
import { createPortal } from "react-dom";
import {
  paneUsageLimit,
  usageLimitedLabel,
  usageLimitResetLabel,
} from "@/lib/usageLimitStatus";
import { compareRecentlyIdle } from "@/lib/idlePaneOrdering";
import {
  buildProjectList,
  groupProjectsByRepo,
  projectNameFor,
  projectStateLabel,
  type ProjectRole,
} from "@/lib/projectList";
import { useProjectOrder } from "@/lib/useProjectOrder";
import { projectHostLabel } from "@/lib/tabHosts";
import { instancesNegotiated, paneNotRunning } from "@/lib/projectInstances";
import { autopilotListStatus } from "@/lib/autopilot";
import { PROJECT_API_URL } from "@/lib/projectDeletion";
import { buildProjectOpenModel, openStateNegotiated } from "@/lib/projectOpenState";
import { DELETE_PROJECT_LABEL, DeleteProjectDialog } from "@/components/project/DeleteProjectDialog";

// Truncate path in the middle to preserve the folder name at the end
// e.g., "/home/shuai/workspace/long-project" -> "/home/.../long-project"
function truncatePath(path: string, maxLength: number = 22): string {
  if (path.length <= maxLength) return path;

  // Handle absolute paths (starting with /)
  const isAbsolute = path.startsWith('/');
  const parts = path.split('/').filter(p => p.length > 0);
  if (parts.length <= 1) return path;

  // Always keep the last part (folder name)
  const lastPart = parts[parts.length - 1];
  const suffix = `.../${lastPart}`;

  // If even with truncation it's too long, just show .../folder
  if (suffix.length + 1 >= maxLength) {
    return (isAbsolute ? '/' : '') + suffix;
  }

  // Try to fit as much of the beginning as possible
  const prefix = isAbsolute ? '/' : '';
  let result = prefix + parts[0];
  const fullSuffix = `/.../${lastPart}`;
  const availableLength = maxLength - fullSuffix.length;

  // Add more path segments from the start if they fit
  for (let i = 1; i < parts.length - 1; i++) {
    const next = result + '/' + parts[i];
    if (next.length > availableLength) break;
    result = next;
  }

  return result + fullSuffix;
}

interface SidebarProps {
  onClose?: () => void;
  onCollapse?: () => void;
  width?: number;
}

const API_URL = PROJECT_API_URL;
type SidebarView = "projects" | "idle";
type SidebarItem = { groupKey: string; projectId?: string };
type DropPlacement = "before" | "after";

function sameSidebarItem(a: SidebarItem | null, b: SidebarItem): boolean {
  return a?.groupKey === b.groupKey && a?.projectId === b.projectId;
}

/// Matches the session screen's fallback so one pane reads the same everywhere.
function paneRowLabel(pane: { label?: string | null; kind: string; pane_id: number }): string {
  return pane.label?.trim() || `${pane.kind === "terminal" ? "Terminal" : "Pane"} ${pane.pane_id}`;
}
const COLLAPSED_GROUPS_STORAGE_KEY = "apas_collapsed_repo_groups";

function parseProjectRole(raw: unknown): ProjectRole {
  if (typeof raw !== "string") return "user";
  const normalized = raw.trim().toLowerCase();
  return normalized === "owner" ? "owner" : "user";
}

function projectRole(project: { isShared?: boolean; shareRole?: ProjectRole }): ProjectRole {
  return project.shareRole ?? (project.isShared ? "user" : "owner");
}

function canAdminActOnRole(viewerRole: ProjectRole, _targetRole: ProjectRole): boolean {
  return viewerRole === "owner";
}

function roleLabel(role: ProjectRole): string {
  return role.charAt(0).toUpperCase() + role.slice(1);
}

interface ShareUser {
  user_id: string;
  user_email: string;
  is_owner: boolean;
  role: ProjectRole;
  created_at?: string;
}

interface ShareListState {
  owner?: ShareUser;
  shares: ShareUser[];
  viewerRole: ProjectRole;
  canManage: boolean;
}

export function Sidebar({ onClose, onCollapse, width }: SidebarProps) {
  const { cliClients, sessions, machines, usageLimits, codexInstances, attachSession, openSessionPane, forgetProject, refreshCliClients, listSessions, sessionId, connected, token } = useStore();
  // Which list the sidebar is showing. Projects answer "where do I want to go";
  // idle agents answer "who is waiting for me", which the project view cannot
  // express — a project with one busy pane reads as working, hiding the rest.
  const [view, setView] = useState<SidebarView>("projects");
  const unreadSessions = useStore((s) => s.unreadSessions);
  const [shareModalOpen, setShareModalOpen] = useState(false);
  const [mounted, setMounted] = useState(false);
  const [availabilityNow, setAvailabilityNow] = useState(() => Date.now());

  // For portal - need to wait for client-side mount
  useEffect(() => {
    setMounted(true);
  }, []);
  useEffect(() => {
    const timer = window.setInterval(() => setAvailabilityNow(Date.now()), 60_000);
    return () => window.clearInterval(timer);
  }, []);
  const [shareSessionId, setShareSessionId] = useState<string | null>(null);
  const [shareProjectId, setShareProjectId] = useState<string | null>(null);
  const [shareCode, setShareCode] = useState<string | null>(null);
  const [shareUrl, setShareUrl] = useState<string | null>(null);
  const [shareLoading, setShareLoading] = useState(false);
  const [shareError, setShareError] = useState<string | null>(null);
  const [isRefreshing, setIsRefreshing] = useState(false);
  const [shareTab, setShareTab] = useState<"invite" | "manage">("invite");
  const [shareUsers, setShareUsers] = useState<ShareListState>({
    shares: [],
    viewerRole: "user",
    canManage: false,
  });
  const [manageLoading, setManageLoading] = useState(false);
  const [removingUserId, setRemovingUserId] = useState<string | null>(null);
  const [transferringUserId, setTransferringUserId] = useState<string | null>(null);
  const [lifecycleLoading, setLifecycleLoading] = useState(false);
  // The project the shared Delete project dialog is open for. It is opened
  // only from the owner's "Delete project…" in the project-access dialog,
  // which closes first.
  const [deleteProjectTarget, setDeleteProjectTarget] = useState<{
    id: string;
    sessionId: string;
    name: string;
    /** What opened the access dialog that led here; focus returns to it. */
    returnFocusTo: HTMLElement | null;
  } | null>(null);
  // The control that opened the project-access dialog.
  const shareOpener = useRef<HTMLElement | null>(null);
  const openStateSupported = useStore(openStateNegotiated);
  const instancesSupported = useStore(instancesNegotiated);
  const projectOpenStates = useStore((s) => s.projectOpenStates);

  // Shared with the collapsed icon rail, so both views list the same projects
  // in the same order (see `lib/projectList.ts`).
  const projects = useMemo(
    () => buildProjectList(sessions, cliClients, machines),
    [cliClients, sessions, machines],
  );

  const waitingAgents = useMemo(
    () => sessions
      // A stopped project's agents are not idle, they are not running.
      .filter((session) => session.isActive)
      .flatMap((session) =>
        (session.panes ?? [])
          // Nor are a stopped machine's, while another machine keeps the
          // project active.
          .filter((pane) => !pane.is_working && !paneNotRunning(pane, session.instances, machines))
          .map((pane) => ({
            session,
            pane,
            awaitingAnswer: pane.awaiting_answer === true,
            usageLimit: paneUsageLimit(session, pane, usageLimits, availabilityNow, codexInstances),
            autopilot: autopilotListStatus(pane.autopilot),
          })),
      ),
    [availabilityNow, codexInstances, machines, sessions, usageLimits],
  );
  const pendingAgents = useMemo(
    () => waitingAgents.filter((agent) => agent.awaitingAnswer),
    [waitingAgents],
  );
  // A tab on autopilot that waits for its next iteration, or holds, is not
  // waiting for its user, so it is not an idle tab. A paused or ended
  // autopilot does need someone: it stays among the idle tabs, with why.
  const autopilotAgents = useMemo(
    () => waitingAgents
      .filter((agent) => !agent.awaitingAnswer && agent.autopilot?.kind === "on")
      .sort(compareRecentlyIdle),
    [waitingAgents],
  );
  const idleAgents = useMemo(
    () => waitingAgents
      .filter((agent) => !agent.awaitingAnswer && !agent.usageLimit && agent.autopilot?.kind !== "on")
      .sort(compareRecentlyIdle),
    [waitingAgents],
  );
  const limitedAgents = useMemo(
    () => waitingAgents
      .filter((agent) => !agent.awaitingAnswer && agent.usageLimit && agent.autopilot?.kind !== "on")
      .sort(compareRecentlyIdle),
    [waitingAgents],
  );

  const renderWaitingAgent = ({
    session,
    pane,
    awaitingAnswer,
    usageLimit,
    autopilot,
  }: (typeof waitingAgents)[number]) => {
    const name = projectNameFor(session);
    // The agent's own machine: a project's panes can run on several.
    const paneHost = pane.hostname || session.hostname;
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
          // Names an agent, so it opens that agent rather than whichever tab
          // the project was last left on.
          openSessionPane(session.id, pane.pane_id);
          onClose?.();
        }}
        className="w-full rounded-lg border border-gray-200 bg-white p-2.5 text-left hover:border-gray-300 dark:border-gray-800 dark:bg-gray-800/60 dark:hover:border-gray-700"
      >
        {/* Project first, then the agent, both emphasised: the project places
            the row and the agent is what you are opening. The host is the
            only detail that can be quiet. */}
        <div className="flex items-center justify-between gap-2">
          <span className="flex min-w-0 flex-1 items-baseline gap-1 truncate text-sm">
            <span className="shrink-0 truncate font-semibold">{name}</span>
            <span aria-hidden="true" className="shrink-0 text-gray-400 dark:text-gray-600">/</span>
            <span className="min-w-0 truncate font-semibold text-indigo-600 dark:text-indigo-400">{paneRowLabel(pane)}</span>
          </span>
          <span className={`shrink-0 rounded-full px-2 py-0.5 text-right text-[0.65rem] font-semibold leading-tight ${
            awaitingAnswer
              ? "bg-amber-100 text-amber-800 dark:bg-amber-950/60 dark:text-amber-200"
              : onAutopilot
              ? "bg-indigo-100 text-indigo-700 dark:bg-indigo-950/60 dark:text-indigo-300"
              : usageLimit
              ? "bg-red-100 text-red-700 dark:bg-red-950/60 dark:text-red-300"
              : "bg-gray-100 text-gray-600 dark:bg-gray-700 dark:text-gray-300"
          }`}>
            {awaitingAnswer ? "Pending answer" : onAutopilot ? "On autopilot" : usageLimit ? usageLimitedLabel(usageLimit) : "Idle"}
          </span>
        </div>
        {(paneHost || resetLabel) && (
          <div className="mt-1 truncate text-xs text-gray-500 dark:text-gray-400">
            {[paneHost, resetLabel].filter(Boolean).join(" · ")}
          </div>
        )}
        {/* On a line of its own that wraps: beside the host on one truncated
            line, the sidebar would cut a pause or end reason short. */}
        {autopilotLabel && (
          <div className="mt-1 break-words text-xs text-gray-500 dark:text-gray-400">{autopilotLabel}</div>
        )}
      </button>
    );
  };

  const defaultGroups = useMemo(() => groupProjectsByRepo(projects), [projects]);
  const { repoGroups, moveGroup, moveProject } = useProjectOrder(defaultGroups);
  const [draggedItem, setDraggedItem] = useState<SidebarItem | null>(null);
  const [dropTarget, setDropTarget] = useState<(SidebarItem & { placement: DropPlacement }) | null>(null);
  const [reorderAnnouncement, setReorderAnnouncement] = useState("");

  const finishDrag = () => {
    setDraggedItem(null);
    setDropTarget(null);
  };

  const moveItem = (from: SidebarItem, to: SidebarItem, placement: DropPlacement) => {
    if (from.projectId && to.projectId && from.groupKey === to.groupKey) {
      moveProject(from.groupKey, from.projectId, to.projectId, placement);
      const project = repoGroups.find((group) => group.key === from.groupKey)
        ?.projects.find((project) => project.projectId === from.projectId);
      setReorderAnnouncement(`Moved ${project?.name ?? "project"} ${placement} its neighbor.`);
    } else if (!from.projectId && !to.projectId) {
      moveGroup(from.groupKey, to.groupKey, placement);
      const group = repoGroups.find((group) => group.key === from.groupKey);
      setReorderAnnouncement(`Moved ${group?.label ?? "repository"} ${placement} its neighbor.`);
    }
  };

  const canDrop = (target: SidebarItem) => {
    if (!draggedItem || sameSidebarItem(draggedItem, target)) return false;
    // Ordering never changes which repository a project belongs to.
    return draggedItem.projectId
      ? !!target.projectId && draggedItem.groupKey === target.groupKey
      : !target.projectId;
  };

  const handleDragStart = (event: DragEvent, item: SidebarItem) => {
    event.stopPropagation();
    setDraggedItem(item);
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("application/x-apas-sidebar-item", JSON.stringify(item));
  };

  const handleDragOver = (event: DragEvent<HTMLElement>, target: SidebarItem) => {
    if (!canDrop(target)) return;
    event.preventDefault();
    event.stopPropagation();
    event.dataTransfer.dropEffect = "move";
    const rect = event.currentTarget.getBoundingClientRect();
    const placement = event.clientY < rect.top + rect.height / 2 ? "before" : "after";
    setDropTarget((previous) => sameSidebarItem(previous, target) && previous?.placement === placement
      ? previous
      : { ...target, placement });
  };

  const handleDrop = (event: DragEvent<HTMLElement>, target: SidebarItem) => {
    if (!canDrop(target) || !draggedItem) return;
    event.preventDefault();
    event.stopPropagation();
    const rect = event.currentTarget.getBoundingClientRect();
    moveItem(draggedItem, target, event.clientY < rect.top + rect.height / 2 ? "before" : "after");
    finishDrag();
  };

  const handleReorderKey = (event: KeyboardEvent, item: SidebarItem) => {
    if (event.key !== "ArrowUp" && event.key !== "ArrowDown") return;
    event.preventDefault();
    event.stopPropagation();
    const ids = item.projectId
      ? repoGroups.find((group) => group.key === item.groupKey)?.projects.map((project) => project.projectId) ?? []
      : repoGroups.map((group) => group.key);
    const index = ids.indexOf(item.projectId ?? item.groupKey);
    const target = ids[index + (event.key === "ArrowUp" ? -1 : 1)];
    if (!target) return;
    moveItem(item, item.projectId
      ? { groupKey: item.groupKey, projectId: target }
      : { groupKey: target }, event.key === "ArrowUp" ? "before" : "after");
  };

  const renderDropIndicator = (item: SidebarItem) => {
    if (!sameSidebarItem(dropTarget, item)) return null;
    return <div aria-hidden="true" className={`pointer-events-none absolute inset-x-0 z-10 h-0.5 bg-blue-500 ${
      dropTarget?.placement === "before" ? "-top-0.5" : "-bottom-0.5"
    }`} />;
  };

  // Collapsed repo groups, persisted to localStorage so the choice survives
  // reloads and the `repoGroups` recompute. Groups default to expanded.
  const [collapsedGroups, setCollapsedGroups] = useState<Set<string>>(() => {
    if (typeof window === "undefined") return new Set();
    try {
      const raw = window.localStorage.getItem(COLLAPSED_GROUPS_STORAGE_KEY);
      return new Set<string>(raw ? (JSON.parse(raw) as string[]) : []);
    } catch {
      return new Set();
    }
  });

  const toggleGroup = (key: string) => {
    setCollapsedGroups((prev) => {
      const next = new Set(prev);
      if (next.has(key)) {
        next.delete(key);
      } else {
        next.add(key);
      }
      try {
        window.localStorage.setItem(
          COLLAPSED_GROUPS_STORAGE_KEY,
          JSON.stringify(Array.from(next)),
        );
      } catch {
        // Ignore storage failures (private mode, quota).
      }
      return next;
    });
  };

  // Repo whose "New instance" modal is open (null = closed).
  const [newInstanceRepo, setNewInstanceRepo] = useState<
    { gitRemote?: string; cloneUrl?: string } | null
  >(null);

  const handleRefresh = () => {
    if (isRefreshing) return;
    setIsRefreshing(true);
    refreshCliClients();
    listSessions();
    // Clear refreshing state after a short delay
    setTimeout(() => {
      setIsRefreshing(false);
    }, 1000);
  };

  const handleProjectClick = (projectId: string) => {
    // Always attach so the server's per-connection session_id stays in sync
    // with the project the user is viewing. Branching on a stale isActive
    // could leave the server routing input to a previously-attached session,
    // surfacing as "Pane worker unavailable" when the wrong CLI receives a
    // pane_id it doesn't know.
    attachSession(projectId);
    // Close sidebar on mobile after selecting a project
    onClose?.();
  };

  const handleShareClick = async (
    e: React.MouseEvent,
    representativeSessionId: string,
    canonicalProjectId: string,
    role: ProjectRole,
  ) => {
    e.stopPropagation();
    // Kept for the Delete project dialog this dialog can lead to: it closes
    // as that one opens, and focus then belongs to this button again.
    shareOpener.current = e.currentTarget instanceof HTMLElement ? e.currentTarget : null;
    setShareSessionId(representativeSessionId);
    setShareProjectId(canonicalProjectId);
    setShareTab(role === "owner" ? "invite" : "manage");
    setShareCode(null);
    setShareUrl(null);
    setShareError(null);
    setShareUsers({
      owner: undefined,
      shares: [],
      viewerRole: role,
      canManage: role === "owner",
    });
    setShareModalOpen(true);
    if (role !== "owner") return;
    setShareLoading(true);

    try {
      const response = await fetch(`${API_URL}/share/generate`, {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${token}`,
        },
        body: JSON.stringify({ session_id: representativeSessionId }),
      });

      if (!response.ok) {
        const error = await response.json();
        throw new Error(error.error || error.message || "Failed to generate share code");
      }

      const data = await response.json();
      setShareCode(data.code);
      setShareUrl(data.share_url);
    } catch (err) {
      setShareError(err instanceof Error ? err.message : "Failed to generate share code");
    } finally {
      setShareLoading(false);
    }
  };

  const [copied, setCopied] = useState(false);

  const copyShareLink = () => {
    if (!shareUrl) return;

    // Try modern clipboard API first, fallback to textarea method
    if (navigator.clipboard && window.isSecureContext) {
      navigator.clipboard.writeText(shareUrl).then(() => {
        setCopied(true);
        setTimeout(() => setCopied(false), 2000);
      });
    } else {
      // Fallback for HTTP
      const textArea = document.createElement("textarea");
      textArea.value = shareUrl;
      textArea.style.position = "fixed";
      textArea.style.left = "-999999px";
      document.body.appendChild(textArea);
      textArea.focus();
      textArea.select();
      try {
        document.execCommand("copy");
        setCopied(true);
        setTimeout(() => setCopied(false), 2000);
      } catch (err) {
        console.error("Failed to copy:", err);
      }
      document.body.removeChild(textArea);
    }
  };

  const fetchShareUsers = async (sessionId: string) => {
    setManageLoading(true);
    setShareError(null);
    try {
      const response = await fetch(`${API_URL}/share/list/${sessionId}`, {
        headers: {
          Authorization: `Bearer ${token}`,
        },
      });

      if (!response.ok) {
        const error = await response.json().catch(() => null);
        throw new Error(error?.message || "Failed to fetch share list");
      }

      const data = await response.json();
      const owner: ShareUser | undefined = data.owner
        ? {
            user_id: data.owner.user_id,
            user_email: data.owner.user_email,
            is_owner: true,
            role: "owner",
            created_at: data.owner.created_at,
          }
        : undefined;
      const shares: ShareUser[] = Array.isArray(data.shares)
        ? data.shares.map((u: Record<string, unknown>) => ({
            user_id: String(u.user_id || ""),
            user_email: String(u.user_email || ""),
            is_owner: false,
            role: parseProjectRole(u.role),
            created_at: typeof u.created_at === "string" ? u.created_at : undefined,
          }))
        : [];
      setShareUsers({
        owner,
        shares,
        viewerRole: parseProjectRole(data.viewer_role),
        canManage: Boolean(data.can_manage),
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to fetch share list";
      console.error("Failed to fetch shares:", message);
      setShareError(message);
    } finally {
      setManageLoading(false);
    }
  };

  const handleRemoveUser = async (userId: string) => {
    if (!shareSessionId) return;

    setRemovingUserId(userId);
    try {
      const response = await fetch(`${API_URL}/share/${shareSessionId}/${userId}`, {
        method: "DELETE",
        headers: {
          Authorization: `Bearer ${token}`,
        },
      });

      if (!response.ok) {
        const error = await response.json().catch(() => null);
        throw new Error(error?.message || "Failed to remove user");
      }

      // Refresh the list
      await fetchShareUsers(shareSessionId);
    } catch (err) {
      const message = err instanceof Error ? err.message : "Failed to remove user";
      console.error("Failed to remove user:", message);
      setShareError(message);
    } finally {
      setRemovingUserId(null);
    }
  };

  const handleTransferOwner = async (user: ShareUser) => {
    if (!shareProjectId) return;
    if (!window.confirm(
      `Transfer this project to ${user.user_email}? You will become an ordinary project user.`,
    )) return;
    setTransferringUserId(user.user_id);
    setShareError(null);
    try {
      const response = await fetch(`${API_URL}/projects/${shareProjectId}/owner`, {
        method: "PATCH",
        headers: {
          "Content-Type": "application/json",
          Authorization: `Bearer ${token}`,
        },
        body: JSON.stringify({ user_id: user.user_id }),
      });
      if (!response.ok) {
        const error = await response.json().catch(() => null);
        throw new Error(error?.error || error?.message || "Failed to transfer ownership");
      }
      setShareModalOpen(false);
      listSessions();
    } catch (err) {
      setShareError(err instanceof Error ? err.message : "Failed to transfer ownership");
    } finally {
      setTransferringUserId(null);
    }
  };

  const handleLeaveProject = async () => {
    if (!shareProjectId) return;
    if (!window.confirm(
      "Leave this project? You will immediately lose access to every instance and its history.",
    )) return;
    setLifecycleLoading(true);
    setShareError(null);
    try {
      const response = await fetch(`${API_URL}/projects/${shareProjectId}/members/me`, {
        method: "DELETE",
        headers: { Authorization: `Bearer ${token}` },
      });
      if (!response.ok) {
        const error = await response.json().catch(() => null);
        throw new Error(error?.error || error?.message || "Failed to leave project");
      }
      forgetProject(shareProjectId);
      setShareModalOpen(false);
      listSessions();
    } catch (err) {
      setShareError(err instanceof Error ? err.message : "Failed to leave project");
    } finally {
      setLifecycleLoading(false);
    }
  };

  // Deleting is the shared Delete project dialog's: it says what is erased,
  // names the machines and takes the project's name. The access dialog only
  // leads to it, and closes so the two never sit on top of each other.
  const openDeleteProject = () => {
    if (!shareProjectId || !shareSessionId) return;
    const entry = projects.find((project) => project.projectId === shareProjectId);
    const session = sessions.find((candidate) => candidate.id === shareSessionId);
    setDeleteProjectTarget({
      id: shareProjectId,
      sessionId: shareSessionId,
      name: entry?.name ?? (session ? projectNameFor(session) : ""),
      returnFocusTo: shareOpener.current,
    });
    setShareModalOpen(false);
  };

  // The machines the Delete project dialog names: those whose agents are
  // stopped first, and offline ones that own tabs. Built only while the
  // dialog is open.
  const deleteProjectModel = useMemo(() => {
    if (!deleteProjectTarget) return null;
    const session = sessions.find((candidate) => candidate.id === deleteProjectTarget.sessionId)
      ?? sessions.find((candidate) => (candidate.projectId ?? candidate.id) === deleteProjectTarget.id);
    return buildProjectOpenModel({
      supported: openStateSupported,
      projectIds: [deleteProjectTarget.id, deleteProjectTarget.sessionId],
      projectName: deleteProjectTarget.name,
      report: projectOpenStates[deleteProjectTarget.id] ?? projectOpenStates[deleteProjectTarget.sessionId],
      session: session ?? null,
      // The session list's roster summary says which machines own tabs,
      // and only a server that reports instances tags them.
      panes: instancesSupported ? session?.panes : undefined,
      instances: instancesSupported ? session?.instances : undefined,
      machines,
      target: null,
      isOwner: true,
    });
  }, [deleteProjectTarget, instancesSupported, machines, openStateSupported, projectOpenStates, sessions]);

  const handleTabChange = (tab: "invite" | "manage") => {
    setShareTab(tab);
    if (tab === "manage" && shareSessionId && shareUsers.viewerRole === "owner") {
      fetchShareUsers(shareSessionId);
    }
  };

  return (
    <div className="w-full h-full border-r border-gray-200 dark:border-gray-800 flex flex-col bg-gray-50 dark:bg-gray-900">
      {/* Header */}
      <div className="p-4 border-b border-gray-200 dark:border-gray-800 flex-shrink-0">
        <div className="flex items-center justify-between">
          <h2 className="font-semibold text-sm text-gray-600 dark:text-gray-400">
            Projects
          </h2>
          <div className="flex items-center gap-1">
            <button
              onClick={() => setNewInstanceRepo({})}
              className="inline-flex items-center gap-1 rounded px-2 py-1 text-xs font-semibold text-emerald-700 hover:bg-emerald-50 dark:text-emerald-300 dark:hover:bg-emerald-950/40"
              title="New project"
              aria-label="New project"
            >
              <Plus className="h-4 w-4" />
              New project
            </button>
            <button
              onClick={handleRefresh}
              disabled={!connected || isRefreshing}
              className={`p-1 rounded disabled:opacity-50 ${
                isRefreshing
                  ? "bg-blue-100 dark:bg-blue-900/30"
                  : "hover:bg-gray-200 dark:hover:bg-gray-700"
              }`}
              title={isRefreshing ? "Refreshing..." : "Refresh"}
            >
              <RefreshCw className={`w-4 h-4 ${isRefreshing ? "animate-spin text-blue-500" : ""}`} />
            </button>
            {/* Collapse button - only visible on desktop */}
            {onCollapse && (
              <button
                onClick={onCollapse}
                className="p-1 hover:bg-gray-200 dark:hover:bg-gray-700 rounded hidden md:block"
                title="Collapse sidebar"
              >
                <ChevronLeft className="w-4 h-4" />
              </button>
            )}
            {/* Close button - only visible on mobile */}
            {onClose && (
              <button
                onClick={onClose}
                className="p-1 hover:bg-gray-200 dark:hover:bg-gray-700 rounded md:hidden"
                title="Close sidebar"
              >
                <X className="w-4 h-4" />
              </button>
            )}
          </div>
        </div>
        <Link href="/code/apps" className="mt-3 flex items-center gap-2 rounded-lg border border-gray-200 bg-white px-3 py-2 text-sm font-medium text-gray-700 hover:border-indigo-300 hover:text-indigo-700 dark:border-gray-700 dark:bg-gray-800 dark:text-gray-200">
          <LayoutGrid aria-hidden="true" className="h-4 w-4 text-indigo-500 dark:text-indigo-300" /> Apps
          <ChevronRight aria-hidden="true" className="ml-auto h-4 w-4 text-gray-400" />
        </Link>
      </div>
      {/* Which question the list is answering */}
      <div className="flex gap-1 border-b border-gray-200 px-2 py-2 dark:border-gray-800">
        {([
          ["projects", "All projects"],
          ["idle", "Idle sessions"],
        ] as const).map(([key, label]) => (
          <button
            key={key}
            type="button"
            aria-pressed={view === key}
            onClick={() => setView(key)}
            className={`flex-1 rounded px-2 py-1 text-xs font-semibold ${
              view === key
                ? "bg-white text-gray-900 shadow-sm dark:bg-gray-800 dark:text-gray-100"
                : "text-gray-500 hover:text-gray-700 dark:text-gray-400 dark:hover:text-gray-200"
            }`}
          >
            {label}
          </button>
        ))}
      </div>

      {view === "idle" ? (
        <div className="flex-1 overflow-y-auto p-2">
          {pendingAgents.length > 0 || idleAgents.length > 0 || limitedAgents.length > 0 || autopilotAgents.length > 0 ? (
            <>
              {pendingAgents.length > 0 && (
                <section aria-labelledby="sidebar-pending-answer-heading">
                  <h3 id="sidebar-pending-answer-heading" className="mb-2 px-1 text-xs font-semibold uppercase tracking-wide text-amber-700 dark:text-amber-300">
                    Pending answer
                  </h3>
                  <div className="space-y-1.5">
                    {pendingAgents.map(renderWaitingAgent)}
                  </div>
                </section>
              )}
              {idleAgents.length > 0 && (
                <div className={`space-y-1.5 ${pendingAgents.length > 0 ? "mt-4 border-t border-gray-200 pt-3 dark:border-gray-800" : ""}`}>
                  {idleAgents.map(renderWaitingAgent)}
                </div>
              )}
              {autopilotAgents.length > 0 && (
                <section
                  aria-labelledby="sidebar-on-autopilot-heading"
                  className={pendingAgents.length > 0 || idleAgents.length > 0 ? "mt-4 border-t border-gray-200 pt-3 dark:border-gray-800" : ""}
                >
                  <h3
                    id="sidebar-on-autopilot-heading"
                    className="mb-2 px-1 text-xs font-semibold uppercase tracking-wide text-indigo-600 dark:text-indigo-300"
                  >
                    On autopilot
                  </h3>
                  <div className="space-y-1.5">
                    {autopilotAgents.map(renderWaitingAgent)}
                  </div>
                </section>
              )}
              {limitedAgents.length > 0 && (
                <section
                  aria-labelledby="sidebar-usage-limited-heading"
                  className={pendingAgents.length > 0 || idleAgents.length > 0 || autopilotAgents.length > 0 ? "mt-4 border-t border-gray-200 pt-3 dark:border-gray-800" : ""}
                >
                  <h3
                    id="sidebar-usage-limited-heading"
                    className="mb-2 px-1 text-xs font-semibold uppercase tracking-wide text-gray-500 dark:text-gray-400"
                  >
                    Usage limited
                  </h3>
                  <div className="space-y-1.5">
                    {limitedAgents.map(renderWaitingAgent)}
                  </div>
                </section>
              )}
            </>
          ) : (
            <div className="py-8 text-center text-sm text-gray-400">
              <FolderOpen className="mx-auto mb-2 h-8 w-8 opacity-50" />
              <p>No idle sessions</p>
              <p className="mt-1 text-xs">
                {sessions.length
                  ? "Every available agent that reported in is working."
                  : "Run `apas register` in a directory to add it"}
              </p>
            </div>
          )}
        </div>
      ) : (
      <div className="flex-1 overflow-y-auto p-2">
        <p id="project-reorder-help" className="sr-only">
          Drag a repository handle to move its group. Drag a project handle to move
          it within its repository. With a handle focused, use the Up and Down arrow keys.
        </p>
        <p role="status" aria-live="polite" className="sr-only">{reorderAnnouncement}</p>
        {projects.length === 0 ? (
          <div className="text-center text-gray-400 text-sm py-8">
            <FolderOpen className="w-8 h-8 mx-auto mb-2 opacity-50" />
            <p>No projects yet</p>
            <p className="text-xs mt-1">Run `apas register` in a directory to add it</p>
          </div>
        ) : (
          <div className="space-y-2">
            {repoGroups.map((group) => {
              const collapsed = collapsedGroups.has(group.key);
              return (
                <div
                  key={group.key}
                  data-repo-key={group.key}
                  className={`relative ${sameSidebarItem(draggedItem, { groupKey: group.key }) ? "opacity-40" : ""}`}
                  onDragOver={(event) => handleDragOver(event, { groupKey: group.key })}
                  onDrop={(event) => handleDrop(event, { groupKey: group.key })}
                  onDragLeave={(event) => {
                    if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropTarget(null);
                  }}
                >
                  {renderDropIndicator({ groupKey: group.key })}
                  <div className="flex items-center gap-1 px-1 py-1">
                    <button
                      type="button"
                      draggable
                      aria-label={`Reorder repository ${group.label}`}
                      aria-describedby="project-reorder-help"
                      aria-keyshortcuts="ArrowUp ArrowDown"
                      title="Drag to reorder, or focus and use Up/Down arrows"
                      onDragStart={(event) => handleDragStart(event, { groupKey: group.key })}
                      onDragEnd={finishDrag}
                      onKeyDown={(event) => handleReorderKey(event, { groupKey: group.key })}
                      className="shrink-0 cursor-grab rounded p-0.5 text-gray-400 hover:bg-gray-200 hover:text-gray-600 focus-visible:outline-2 focus-visible:outline-blue-500 active:cursor-grabbing dark:hover:bg-gray-700 dark:hover:text-gray-200"
                    >
                      <GripVertical aria-hidden="true" className="h-3.5 w-3.5" />
                    </button>
                    <button
                      onClick={() => toggleGroup(group.key)}
                      className="flex flex-1 min-w-0 items-center gap-1 text-xs font-semibold text-gray-500 dark:text-gray-400 hover:text-gray-700 dark:hover:text-gray-200 select-none"
                      title={group.isNoRemote ? "Projects with no git remote" : group.key}
                    >
                      {collapsed ? (
                        <ChevronRight className="w-3.5 h-3.5 flex-shrink-0" />
                      ) : (
                        <ChevronDown className="w-3.5 h-3.5 flex-shrink-0" />
                      )}
                      <span className="truncate flex-1 text-left">{group.label}</span>
                      <span className="font-normal text-gray-400 dark:text-gray-500">
                        {group.projects.length}
                      </span>
                    </button>
                    {!group.isNoRemote && (
                      <button
                        onClick={() =>
                          setNewInstanceRepo({ gitRemote: group.key, cloneUrl: group.cloneUrl })
                        }
                        className="flex-shrink-0 rounded p-0.5 text-gray-400 hover:bg-gray-200 hover:text-emerald-600 dark:hover:bg-gray-700"
                        title={`Create a new instance under ${group.label}`}
                      >
                        <Plus className="w-3.5 h-3.5" />
                      </button>
                    )}
                  </div>
                  {!collapsed && (
                    <div className="mt-1 ml-2 pl-1.5 border-l border-gray-200 dark:border-gray-800 space-y-1">
                      {group.projects.map((project) => (
              <div
                key={project.projectId}
                data-project-id={project.projectId}
                className={`relative ${sameSidebarItem(draggedItem, { groupKey: group.key, projectId: project.projectId }) ? "opacity-40" : ""}`}
                onDragOver={(event) => handleDragOver(event, { groupKey: group.key, projectId: project.projectId })}
                onDrop={(event) => handleDrop(event, { groupKey: group.key, projectId: project.projectId })}
              >
                {renderDropIndicator({ groupKey: group.key, projectId: project.projectId })}
                <div
                  onClick={project.sessionId !== null ? () => handleProjectClick(project.sessionId) : undefined}
                  className={`w-full flex items-center gap-2 px-3 py-2 rounded-lg text-left text-sm transition-colors ${project.sessionId !== null ? "cursor-pointer" : ""} ${
                    project.sessionId !== null && sessionId === project.sessionId
                      ? "bg-blue-100 dark:bg-blue-900 text-blue-700 dark:text-blue-300"
                      : "hover:bg-gray-200 dark:hover:bg-gray-800"
                  }`}
                >
                  {group.projects.length > 1 && (
                    <button
                      type="button"
                      draggable
                      aria-label={`Reorder project ${project.workingDir}`}
                      aria-describedby="project-reorder-help"
                      aria-keyshortcuts="ArrowUp ArrowDown"
                      title="Drag within this repository, or focus and use Up/Down arrows"
                      onClick={(event) => event.stopPropagation()}
                      onDragStart={(event) => handleDragStart(event, { groupKey: group.key, projectId: project.projectId })}
                      onDragEnd={finishDrag}
                      onKeyDown={(event) => handleReorderKey(event, { groupKey: group.key, projectId: project.projectId })}
                      className="shrink-0 cursor-grab rounded p-0.5 text-gray-400 hover:bg-gray-300 hover:text-gray-600 focus-visible:outline-2 focus-visible:outline-blue-500 active:cursor-grabbing dark:hover:bg-gray-700 dark:hover:text-gray-200"
                    >
                      <GripVertical aria-hidden="true" className="h-3.5 w-3.5" />
                    </button>
                  )}
                  {/* Green while something runs the project. That is not its
                      state: an open project whose machines are away runs
                      nowhere, and a closed one can still run on a machine
                      the close could not reach. The state is the word below. */}
                  <div
                    data-testid="project-running-dot"
                    title={project.isActive ? "A machine is running this project" : "No machine is running this project"}
                    className={`w-2 h-2 rounded-full flex-shrink-0 ${
                      project.isActive ? "bg-green-500" : "bg-gray-400"
                    }`}
                  />
                  <div className="flex-1 min-w-0">
                    {(() => {
                      // One row per project however many machines run it:
                      // the primary host plus how many more ("zoo-005 +1").
                      const host = projectHostLabel(project.instances, project.hostname);
                      return host.primaryHost && (
                        <div className="text-xs text-gray-500 truncate" title={host.title}>
                          {host.additionalCount > 0 ? (
                            <>
                              <span aria-hidden="true">{host.text}</span>
                              <span className="sr-only">{host.spoken}</span>
                            </>
                          ) : host.primaryHost}
                        </div>
                      );
                    })()}
                    <div className="font-medium overflow-hidden whitespace-nowrap flex items-center gap-1.5" title={project.workingDir}>
                      <span className="truncate">
                        {truncatePath(project.workingDir, width ? Math.max(12, Math.floor((width - 56) / 7.5)) : 22)}
                      </span>
                      {project.sessionId !== null && unreadSessions.has(project.sessionId) && sessionId !== project.sessionId && (
                        <span
                          className="inline-block w-2 h-2 rounded-full bg-blue-500 flex-shrink-0 animate-pulse"
                          title="New activity since you last viewed this session"
                        />
                      )}
                    </div>
                    {project.isShared && (
                      <div className="flex items-center gap-1 text-xs text-blue-500">
                        <Users className="h-3 w-3 shrink-0" />
                        <span className="truncate">Shared by {project.ownerEmail}</span>
                      </div>
                    )}
                    <div className="flex items-center gap-2 text-xs text-gray-500">
                      {/* The project's state, Open or Closed: what the server
                          recorded, or, where it has recorded none, open
                          while something runs it. */}
                      <span className="shrink-0" data-testid="project-open-state">
                        {projectStateLabel(project)}
                        {project.sessionId !== null && project.openState === "closed" && project.createdAt
                          ? ` · ${new Date(project.createdAt).toLocaleDateString()}`
                          : ""}
                      </span>
                      {project.sessionId !== null && <PaneStatusDots panes={project.panes} isActive={project.isActive} instances={project.instances} machines={machines} />}
                    </div>
                    {project.sessionId === null && (
                      <Link
                        href={project.machinesHref}
                        onClick={() => onClose?.()}
                        aria-label={`View ${project.name} on Machines`}
                        className="inline-block rounded text-xs text-blue-600 hover:underline focus-visible:outline-2 focus-visible:outline-blue-500 dark:text-blue-400"
                      >
                        View on Machines
                      </Link>
                    )}
                  </div>
                  {project.sessionId !== null && <button
                    onClick={(e) => handleShareClick(
                      e,
                      project.sessionId,
                      project.projectId,
                      projectRole(project),
                    )}
                    className="p-1 hover:bg-gray-300 dark:hover:bg-gray-600 rounded opacity-50 hover:opacity-100 flex-shrink-0"
                    title={projectRole(project) === "owner" ? "Manage project access" : "Project actions"}
                  >
                    {projectRole(project) === "owner" ? (
                      <Share2 className="w-4 h-4" />
                    ) : (
                      <MoreHorizontal className="w-4 h-4" />
                    )}
                  </button>}
                </div>
              </div>
                      ))}
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
      )}

      {/* Every account administers its own virtual cluster here: the machines
          it registered and the projects hosted on them. System administration
          is a separate surface with its own login, deliberately unlinked. */}
      <div className="border-t border-gray-200 dark:border-gray-800 p-2 flex-shrink-0">
        <Link
          href="/machines"
          className="flex items-center gap-2 px-3 py-2 rounded-lg text-sm text-gray-600 dark:text-gray-400 hover:bg-gray-200 dark:hover:bg-gray-800 transition-colors"
        >
          <Server className="w-4 h-4" />
          My Cluster
        </Link>
      </div>

      {/* Share Modal - rendered via portal to escape transform context */}
      {shareModalOpen && mounted && createPortal(
        <div className="fixed inset-0 bg-black/50 flex items-center justify-center z-[100]" onClick={() => setShareModalOpen(false)}>
          <div className="bg-white dark:bg-gray-800 rounded-lg max-w-md w-full mx-4 shadow-xl" onClick={(e) => e.stopPropagation()}>
            {/* Header */}
            <div className="flex items-center justify-between p-4 border-b border-gray-200 dark:border-gray-700">
              <h3 className="text-lg font-semibold">Project Access</h3>
              <button
                onClick={() => setShareModalOpen(false)}
                className="p-1 hover:bg-gray-200 dark:hover:bg-gray-700 rounded"
              >
                <X className="w-5 h-5" />
              </button>
            </div>

            {/* Tabs */}
            <div className="flex border-b border-gray-200 dark:border-gray-700">
              {shareUsers.viewerRole === "owner" && (
                <button
                  onClick={() => handleTabChange("invite")}
                  className={`flex-1 px-4 py-2 text-sm font-medium transition-colors ${
                    shareTab === "invite"
                      ? "border-b-2 border-blue-500 text-blue-600 dark:text-blue-400"
                      : "text-gray-500 hover:text-gray-700 dark:hover:text-gray-300"
                  }`}
                >
                  Invite
                </button>
              )}
              <button
                onClick={() => handleTabChange("manage")}
                className={`flex-1 px-4 py-2 text-sm font-medium transition-colors ${
                  shareTab === "manage"
                    ? "border-b-2 border-blue-500 text-blue-600 dark:text-blue-400"
                    : "text-gray-500 hover:text-gray-700 dark:hover:text-gray-300"
                }`}
              >
                Manage Access
              </button>
            </div>

            {/* Content */}
            <div className="p-4">
              {shareTab === "invite" ? (
                <>
                  {shareLoading ? (
                    <div className="text-center py-8">
                      <div className="animate-spin w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full mx-auto"></div>
                      <p className="mt-2 text-gray-500">Generating share link...</p>
                    </div>
                  ) : shareError ? (
                    <div className="text-center py-4">
                      <p className="text-red-500">{shareError}</p>
                    </div>
                  ) : (
                    <div>
                      <p className="text-sm text-gray-600 dark:text-gray-400 mb-4">
                        This link shares only this project: its history and owner-hosted runtimes.
                        It does not grant cluster, machine, or unrelated-project access. If an
                        instance is hosted in another cluster, that cluster owner must separately
                        grant access to the selected hosting machine; their cluster policy chooses
                        the default AI agent for projects the user creates there. The link expires
                        in 24 hours.
                      </p>

                      <div className="mb-4">
                        <label className="block text-sm font-medium mb-1">Share Code</label>
                        <div className="font-mono text-2xl tracking-wider text-center py-2 bg-gray-100 dark:bg-gray-700 rounded">
                          {shareCode}
                        </div>
                      </div>

                      <div className="mb-4">
                        <label className="block text-sm font-medium mb-1">Share Link</label>
                        <div className="flex gap-2">
                          <input
                            type="text"
                            readOnly
                            value={shareUrl || ""}
                            className="flex-1 px-3 py-2 border rounded bg-gray-50 dark:bg-gray-700 text-sm font-mono"
                          />
                          <button
                            onClick={copyShareLink}
                            className={`px-4 py-2 text-white rounded transition-colors ${
                              copied ? "bg-green-500" : "bg-blue-500 hover:bg-blue-600"
                            }`}
                          >
                            {copied ? "Copied!" : "Copy"}
                          </button>
                        </div>
                      </div>
                    </div>
                  )}
                </>
              ) : shareUsers.viewerRole === "user" ? (
                <div className="space-y-4">
                  <div>
                    <h4 className="font-medium">Leave project</h4>
                    <p className="mt-1 text-sm text-gray-600 dark:text-gray-400">
                      You will immediately lose access to every project instance and its history.
                    </p>
                  </div>
                  {shareError && <p className="text-sm text-red-500">{shareError}</p>}
                  <button
                    onClick={handleLeaveProject}
                    disabled={lifecycleLoading}
                    className="flex w-full items-center justify-center gap-2 rounded bg-red-600 px-4 py-2 text-sm font-medium text-white hover:bg-red-700 disabled:opacity-50"
                  >
                    <LogOut className="h-4 w-4" />
                    {lifecycleLoading ? "Leaving…" : "Leave project"}
                  </button>
                </div>
              ) : (
                <>
                  {manageLoading ? (
                    <div className="text-center py-8">
                      <div className="animate-spin w-8 h-8 border-4 border-blue-500 border-t-transparent rounded-full mx-auto"></div>
                      <p className="mt-2 text-gray-500">Loading users...</p>
                    </div>
                  ) : (
                    <div className="space-y-2">
                      <p className="text-sm text-gray-600 dark:text-gray-400 mb-1">
                        Users with access to this project only:
                      </p>
                      <p className="text-xs text-gray-500 mb-3">
                        Your role: {roleLabel(shareUsers.viewerRole)}
                      </p>
                      {shareError && (
                        <p className="text-sm text-red-500 mb-3">{shareError}</p>
                      )}
                      {/* Owner */}
                      {shareUsers.owner && (
                        <div className="flex items-center justify-between gap-3 p-3 bg-gray-50 dark:bg-gray-700 rounded-lg">
                          <div className="flex items-center gap-2 min-w-0">
                            <Crown className="w-4 h-4 text-yellow-500 flex-shrink-0" />
                            <div className="min-w-0">
                              <div className="font-medium text-sm truncate">{shareUsers.owner.user_email}</div>
                              <div className="text-xs text-gray-500">Owner</div>
                            </div>
                          </div>
                          <span className="text-xs px-2 py-1 rounded bg-yellow-100 text-yellow-700 dark:bg-yellow-900/30 dark:text-yellow-300">
                            Owner
                          </span>
                        </div>
                      )}

                      {/* Shared users */}
                      {shareUsers.shares.length === 0 ? (
                        <div className="text-center py-4 text-gray-500 text-sm">
                          This project has not been shared yet
                        </div>
                      ) : (
                        shareUsers.shares.map((user) => {
                          const canActOnUser = shareUsers.canManage && canAdminActOnRole(shareUsers.viewerRole, user.role);
                          const removePending = removingUserId === user.user_id;

                          return (
                            <div
                              key={user.user_id}
                              className="flex items-center justify-between gap-3 p-3 bg-gray-50 dark:bg-gray-700 rounded-lg"
                            >
                              <div className="flex items-center gap-2 min-w-0">
                                <Users className="w-4 h-4 text-blue-500 flex-shrink-0" />
                                <div className="min-w-0">
                                  <div className="font-medium text-sm truncate">{user.user_email}</div>
                                  <div className="text-xs text-gray-500">
                                    {user.created_at
                                      ? `Shared ${new Date(user.created_at).toLocaleDateString()}`
                                      : "Shared"}
                                  </div>
                                </div>
                              </div>
                              <div className="flex items-center gap-2">
                                <span className="text-xs px-2 py-1 rounded bg-blue-100 text-blue-700 dark:bg-blue-900/30 dark:text-blue-300">
                                  User
                                </span>
                                <button
                                  onClick={() => handleTransferOwner(user)}
                                  disabled={!canActOnUser || transferringUserId !== null}
                                  className="p-2 text-amber-600 hover:bg-amber-100 dark:hover:bg-amber-900/30 rounded transition-colors disabled:opacity-50"
                                  title="Transfer ownership"
                                >
                                  {transferringUserId === user.user_id ? (
                                    <div className="w-4 h-4 border-2 border-amber-600 border-t-transparent rounded-full animate-spin" />
                                  ) : (
                                    <ArrowRightLeft className="w-4 h-4" />
                                  )}
                                </button>
                                <button
                                  onClick={() => handleRemoveUser(user.user_id)}
                                  disabled={!canActOnUser || removePending}
                                  className="p-2 text-red-500 hover:bg-red-100 dark:hover:bg-red-900/30 rounded transition-colors disabled:opacity-50"
                                  title="Remove access"
                                >
                                  {removePending ? (
                                    <div className="w-4 h-4 border-2 border-red-500 border-t-transparent rounded-full animate-spin" />
                                  ) : (
                                    <Trash2 className="w-4 h-4" />
                                  )}
                                </button>
                              </div>
                            </div>
                          );
                        })
                      )}

                      {/* The owner's only. Deleting has a dialog of its own,
                          shared with the project view and the cluster page;
                          leaving a project is the other branch above. */}
                      {shareUsers.viewerRole === "owner" && <div className="mt-6 border-t border-gray-200 pt-4 dark:border-gray-700">
                        <h4 className="font-medium">Delete project</h4>
                        <p className="mt-1 text-xs text-gray-600 dark:text-gray-400">
                          Deleting erases the project from the APAS server and cannot be undone. Closing a project deletes nothing. The next step says what is erased and asks for the project&apos;s name.
                        </p>
                        <button
                          type="button"
                          onClick={openDeleteProject}
                          disabled={!shareProjectId}
                          className="mt-2 flex w-full items-center justify-center gap-2 rounded border border-red-300 px-4 py-2 text-sm font-medium text-red-700 hover:bg-red-50 disabled:opacity-50 dark:border-red-800 dark:text-red-300 dark:hover:bg-red-950/40"
                        >
                          <Trash2 className="h-4 w-4" />
                          {DELETE_PROJECT_LABEL}
                        </button>
                      </div>}
                    </div>
                  )}
                </>
              )}
            </div>
          </div>
        </div>,
        document.body
      )}

      {/* In a portal like the access dialog: the sidebar sits in a
          transformed container, which would otherwise position the dialog. */}
      {deleteProjectTarget && mounted && createPortal(
        <DeleteProjectDialog
          project={{ id: deleteProjectTarget.id, name: deleteProjectTarget.name }}
          stoppedFirstHosts={deleteProjectModel?.stoppedFirstHosts}
          offlineTabOwnerHosts={deleteProjectModel?.offlineTabOwnerHosts}
          onClose={() => setDeleteProjectTarget(null)}
          returnFocusTo={deleteProjectTarget.returnFocusTo}
        />,
        document.body,
      )}

      {newInstanceRepo && (
        <CreateInstanceModal
          key={newInstanceRepo.gitRemote || "new-project"}
          open
          onClose={() => setNewInstanceRepo(null)}
          gitRemote={newInstanceRepo.gitRemote}
          cloneUrl={newInstanceRepo.cloneUrl}
        />
      )}
      {/* Sidebar footer: low-traffic, always-visible chrome. */}
      <div className="mt-auto flex-shrink-0 border-t border-gray-200 p-3 dark:border-gray-800">
        <ThemePicker />
      </div>
    </div>
  );
}
