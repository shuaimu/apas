"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import { AlertTriangle } from "lucide-react";
import { codexButton, codexPrimaryButton } from "@/components/codex/CodexDialog";
import { CodexSignInFlow } from "@/components/codex/CodexSignInFlow";
import {
  codexInstanceOfPane,
  codexInstanceStateText,
  CODEX_TAB_DELETED_STATUS,
  CODEX_TAB_SIGNED_OUT_STATUS,
  type CodexMachineEntry,
} from "@/lib/codexInstances";
import { useStore, type PaneConfig } from "@/lib/store";
import { subscribeTerminal } from "@/lib/terminalBus";
import { applyTerminalEvent, createTerminalRenderState, type TerminalRenderState } from "@/lib/terminalReconciler";

type CodexTab = Pick<PaneConfig, "pane_id" | "provider" | "kind" | "machine_id" | "hostname" | "codex_instance">;

/** A tab on a named Codex login. Every other tab, Codex on Default included,
 *  has nothing of what is here. */
function onNamedLogin(pane: CodexTab | null | undefined): pane is CodexTab {
  return pane?.provider === "codex" && Boolean(pane.codex_instance);
}

const NO_SCREEN = { write: () => {}, reset: () => {} };

/**
 * With what status each tab's terminal ended, for the tabs on a named login.
 * A tab that runs, or has not said, has no entry. Terminal frames bypass the
 * store, so this listens beside the terminal view; the bytes are dropped.
 *
 * `attachPaneId` is a tab whose terminal nothing on this screen shows: its
 * state is asked for here, once per connection.
 */
export function useCodexTabExits(panes: CodexTab[], attachPaneId?: number | null): Record<number, string> {
  const sessionId = useStore((state) => state.sessionId);
  const ready = useStore((state) => state.connected && state.isAttached);
  const attachTerminal = useStore((state) => state.attachTerminal);
  const [exits, setExits] = useState<{ sessionId: string | null; statuses: Record<number, string> }>({ sessionId, statuses: {} });
  const seen = useRef(new Map<number, TerminalRenderState>());
  const asked = useRef(new Set<number>());
  // The roster is a new array on every frame that touches it.
  const listenedTo = panes.filter(onNamedLogin).map((pane) => pane.pane_id).sort((a, b) => a - b).join(",");

  // Pane ids belong to one project's session.
  useEffect(() => () => {
    seen.current = new Map();
    asked.current = new Set();
  }, [sessionId]);

  useEffect(() => {
    if (!listenedTo) return;
    const subscriptions = listenedTo.split(",").map(Number).map((paneId) => subscribeTerminal(paneId, (event) => {
      if (event.kind === "output") return;
      const terminal = seen.current.get(paneId) ?? createTerminalRenderState();
      seen.current.set(paneId, terminal);
      if (!applyTerminalEvent(terminal, event, NO_SCREEN)) return;
      const status = terminal.lifecycle === "exited" ? terminal.status : undefined;
      setExits((current) => {
        const known = current.sessionId === sessionId ? current.statuses : {};
        if (current.sessionId === sessionId && known[paneId] === status) return current;
        const statuses = { ...known };
        if (status === undefined) delete statuses[paneId];
        else statuses[paneId] = status;
        return { sessionId, statuses };
      });
    }));
    return () => subscriptions.forEach((unsubscribe) => unsubscribe());
  }, [listenedTo, sessionId]);

  const listening = attachPaneId != null && listenedTo.split(",").includes(String(attachPaneId));
  useEffect(() => {
    if (!ready) {
      asked.current = new Set();
      return;
    }
    if (attachPaneId == null || !listening || asked.current.has(attachPaneId)) return;
    asked.current.add(attachPaneId);
    attachTerminal(attachPaneId);
  }, [attachPaneId, attachTerminal, listening, ready, sessionId]);

  return useMemo(() => exits.sessionId === sessionId ? exits.statuses : {}, [exits, sessionId]);
}

export interface CodexTabNoticeModel {
  text: string;
  /** What this person can do about it here. */
  action?: "sign_in" | "continue_sign_in" | "reboot";
}

/**
 * Why a tab on a named login cannot work, and what helps. What the machine's
 * view says comes first; the status the terminal ended with adds what the view
 * cannot say: that a login which is signed in again still needs its tab's
 * agent rebooted.
 */
export function codexTabNotice(
  pane: CodexTab,
  entry: CodexMachineEntry | undefined,
  exitStatus: string | undefined,
): CodexTabNoticeModel | undefined {
  if (!onNamedLogin(pane)) return undefined;
  const view = entry?.accessible ? entry : undefined;
  const instance = view?.instances.find((candidate) => candidate.instanceId === pane.codex_instance);
  // An older APAS, or a machine that cannot keep logins, lists none. That
  // does not mean this one was deleted.
  const listed = view?.supported === true && !view.unavailableReason;
  if (exitStatus === CODEX_TAB_DELETED_STATUS || (listed && !instance)) return { text: CODEX_TAB_DELETED_STATUS };
  const stoppedForSignOut = exitStatus === CODEX_TAB_SIGNED_OUT_STATUS;
  if (instance?.state === "signed_in") {
    return stoppedForSignOut
      ? {
          text: `This tab stopped when its Codex login was signed out. "${instance.name}" is signed in again: ${codexInstanceStateText(instance)}. Reboot this tab's agent to continue the conversation with it.`,
          action: "reboot",
        }
      : undefined;
  }
  if (instance?.state !== "signed_out" && !stoppedForSignOut) return undefined;
  if (instance?.signingIn?.mine) return { text: CODEX_TAB_SIGNED_OUT_STATUS, action: "continue_sign_in" };
  return {
    text: instance?.signingIn ? `${CODEX_TAB_SIGNED_OUT_STATUS} Someone is signing in to it now.` : CODEX_TAB_SIGNED_OUT_STATUS,
    action: instance?.canSignIn ? "sign_in" : undefined,
  };
}

/** The name of the login a tab runs on, for people who may see it. */
export function useCodexTabLoginName(pane: CodexTab | null | undefined): string | undefined {
  return useStore((state) => pane?.provider === "codex" ? codexInstanceOfPane(state.codexInstances, pane)?.name : undefined);
}

/**
 * The selected tab's notice, with **Sign in** or the reboot it needs. Render
 * it for every tab on a named login, keyed by the tab, and pass `hidden` when
 * another reason stands first: a sign-in that is open stays open, also while
 * the machine's view is gone for a moment.
 */
export function CodexTabLoginNotice({ pane, sessionId, hostname, exitStatus, hidden = false, onReboot, rebootDisabledReason, variant = "desktop" }: {
  pane: CodexTab;
  sessionId: string | null;
  hostname: string;
  exitStatus: string | undefined;
  hidden?: boolean;
  /** Asks before it reboots the tab's agent. */
  onReboot: () => void;
  rebootDisabledReason?: string;
  variant?: "desktop" | "mobile";
}) {
  const machineId = pane.machine_id ?? null;
  const entry = useStore((state) => machineId ? state.codexInstances[machineId] : undefined);
  const [signingIn, setSigningIn] = useState(false);
  const notice = hidden ? undefined : codexTabNotice(pane, entry, exitStatus);
  const name = useCodexTabLoginName(pane);
  const mobile = variant === "mobile";

  return (
    <>
      {notice && (
        <div
          role="status"
          data-testid="codex-tab-notice"
          className={mobile
            ? "mx-4 my-3 shrink-0 rounded-xl border border-amber-300 bg-amber-50 px-3 py-2 text-sm text-amber-900 dark:border-amber-900 dark:bg-amber-950/40 dark:text-amber-200"
            : "flex flex-shrink-0 flex-wrap items-center gap-2 border-b border-amber-200 bg-amber-50 px-3 py-2 text-sm text-amber-900 dark:border-amber-900 dark:bg-amber-950/30 dark:text-amber-200"}
        >
          <p className={mobile ? "flex items-start gap-2" : "min-w-0 flex-1 basis-56 break-words"}>
            {mobile && <AlertTriangle aria-hidden="true" className="mt-0.5 h-4 w-4 shrink-0" />}
            <span className="min-w-0 break-words">{notice.text}</span>
          </p>
          {notice.action && (
            <div className={mobile ? "mt-2 flex flex-wrap gap-2" : "flex shrink-0 gap-2"}>
              {notice.action === "reboot" ? (
                <button
                  type="button"
                  className={codexButton}
                  disabled={Boolean(rebootDisabledReason)}
                  title={rebootDisabledReason}
                  onClick={onReboot}
                >
                  Reboot this tab&apos;s agent
                </button>
              ) : (
                <button
                  type="button"
                  className={codexPrimaryButton}
                  aria-label={name ? `${notice.action === "sign_in" ? "Sign in" : "Continue signing in"} to ${name}` : undefined}
                  onClick={() => setSigningIn(true)}
                >
                  {notice.action === "sign_in" ? "Sign in" : "Continue"}
                </button>
              )}
            </div>
          )}
        </div>
      )}
      {signingIn && machineId && pane.codex_instance && (
        <CodexSignInFlow
          machineId={machineId}
          sessionId={sessionId}
          instanceId={pane.codex_instance}
          hostname={hostname}
          onClose={() => setSigningIn(false)}
        />
      )}
    </>
  );
}
