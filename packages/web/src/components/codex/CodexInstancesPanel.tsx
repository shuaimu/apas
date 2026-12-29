"use client";

import { useCallback, useEffect, useId, useRef, useState } from "react";
import { useConfirmDialog, type ConfirmRequest } from "@/components/cluster/ConfirmDialog";
import {
  codexAccountText,
  codexDefaultLoginDetail,
  codexDeleteConfirmation,
  codexInstanceStateText,
  codexMachineOfflineText,
  codexMachineTooOldText,
  codexNoViewText,
  codexRunningTabsText,
  codexSignOutConfirmation,
  codexUsageText,
  CODEX_INSTANCES_CAPABILITY,
  CODEX_NO_ACCESS_TEXT,
  normalizeCodexInstanceName,
  type CodexConfirmation,
  type CodexInstance,
} from "@/lib/codexInstances";
import { NOTHING_SENT_TEXT } from "@/lib/projectOpenState";
import { useStore } from "@/lib/store";
import {
  codexButton,
  codexDangerButton,
  CodexDialog,
  codexError,
  codexField,
  codexMuted,
  codexPrimaryButton,
} from "./CodexDialog";
import { CodexSignInFlow } from "./CodexSignInFlow";
import { useCodexInstanceRequest, type CodexRequestSlot } from "./useCodexInstanceRequest";

export interface CodexInstancesPanelProps {
  machineId: string;
  /** The session through which this person reaches the machine. Someone with a
   *  project share only must name one; leave it out on the Machines page. */
  sessionId?: string | null;
  hostname: string;
  /** Open the form for a new login at once. */
  startAdding?: boolean;
}

/**
 * One machine's named Codex logins, and what this person may do with them.
 *
 * Every control comes from a flag in the view the server sent for this
 * person. Nothing here works out a role, and a hidden button is not the
 * check: the server decides each request again.
 */
export function CodexInstancesPanel({ machineId, sessionId, hostname, startAdding = false }: CodexInstancesPanelProps) {
  const entry = useStore((state) => state.codexInstances[machineId]);
  const connected = useStore((state) => state.connected);
  const negotiated = useStore((state) => state.negotiatedCapabilities.has(CODEX_INSTANCES_CAPABILITY));
  const [signingInTo, setSigningInTo] = useState<string | null>(null);
  const { requestConfirm, confirmDialog } = useConfirmDialog();

  // The last request of each row and of the add form, kept here and not in
  // them: a reconnect takes the rows away for a moment, and "not confirmed"
  // must still be there when they are back.
  const dismiss = useStore((state) => state.dismissCodexInstanceRequest);
  const [requestIds, setRequestIds] = useState<Record<string, string | null>>({});
  const slotFor = useCallback((key: string): CodexRequestSlot => ({
    requestId: requestIds[key] ?? null,
    setRequestId: (requestId) => setRequestIds((current) => ({ ...current, [key]: requestId })),
  }), [requestIds]);
  const heldIds = useRef(requestIds);
  useEffect(() => { heldIds.current = requestIds; }, [requestIds]);
  useEffect(() => () => {
    for (const requestId of Object.values(heldIds.current)) if (requestId) dismiss(requestId);
  }, [dismiss]);

  if (!entry) {
    return (
      <p role="status" className={`break-words ${codexMuted}`}>
        {!connected
          ? NOTHING_SENT_TEXT
          : negotiated ? codexNoViewText(hostname) : "This APAS server does not support named Codex logins."}
      </p>
    );
  }
  if (!entry.accessible) return <p role="status" className={codexMuted}>{CODEX_NO_ACCESS_TEXT}</p>;

  return (
    <div className="space-y-3">
      {!entry.online && <p role="status" className={`break-words ${codexMuted}`}>{codexMachineOfflineText(hostname)}</p>}
      {entry.online && !entry.supported && <p role="status" className={`break-words ${codexMuted}`}>{codexMachineTooOldText(hostname)}</p>}
      {entry.unavailableReason && <p role="status" className={`break-words ${codexMuted}`}>{entry.unavailableReason}</p>}
      {entry.instances.length === 0 ? (
        // An older daemon has not said that there are none.
        entry.supported && (
          <p className={`break-words ${codexMuted}`}>
            {`No named Codex logins. Codex tabs use Default: ${codexDefaultLoginDetail(entry, hostname).replace(/^(Your|The) /, (word) => word.toLowerCase())}.`}
          </p>
        )
      ) : (
        <ul aria-label={`Codex logins on ${hostname}`} className="divide-y divide-gray-200 dark:divide-gray-700">
          {entry.instances.map((instance) => (
            <InstanceRow
              key={instance.instanceId}
              machineId={machineId}
              sessionId={sessionId}
              hostname={hostname}
              instance={instance}
              slot={slotFor(instance.instanceId)}
              requestConfirm={requestConfirm}
              onSignIn={() => setSigningInTo(instance.instanceId)}
            />
          ))}
        </ul>
      )}
      {entry.canAdd && (
        <AddLogin machineId={machineId} sessionId={sessionId} hostname={hostname} slot={slotFor("add")} startOpen={startAdding} />
      )}
      {signingInTo && (
        <CodexSignInFlow
          machineId={machineId}
          sessionId={sessionId}
          instanceId={signingInTo}
          hostname={hostname}
          onClose={() => setSigningInTo(null)}
        />
      )}
      {/* The shared dialog's buttons are lower than a phone's touch target. */}
      {confirmDialog && <div className="[&_button]:min-h-11 md:[&_button]:min-h-0">{confirmDialog}</div>}
    </div>
  );
}

/** The panel in a dialog, or in a sheet on a phone. Render it while it is
 *  open. The login step of a new tab opens it, because a person with a
 *  project share only does not see the machine on the Machines page. */
export function CodexInstancesDialog({ onClose, ...panel }: CodexInstancesPanelProps & { onClose: () => void }) {
  return (
    <CodexDialog title={`Codex logins on ${panel.hostname}`} onClose={onClose}>
      <CodexInstancesPanel {...panel} />
    </CodexDialog>
  );
}

function confirmation(text: CodexConfirmation, onConfirm: () => void): ConfirmRequest {
  return {
    title: text.title,
    body: text.body.map((paragraph) => <p key={paragraph} className="break-words">{paragraph}</p>),
    confirmLabel: text.confirmLabel,
    tone: "danger",
    onConfirm,
  };
}

function InstanceRow({ machineId, sessionId, hostname, instance, slot, requestConfirm, onSignIn }: {
  machineId: string;
  sessionId?: string | null;
  hostname: string;
  instance: CodexInstance;
  slot: CodexRequestSlot;
  requestConfirm: (request: ConfirmRequest) => void;
  onSignIn: () => void;
}) {
  const change = useCodexInstanceRequest(machineId, sessionId, hostname, slot);
  const [renaming, setRenaming] = useState(false);
  const renameButton = useRef<HTMLButtonElement | null>(null);
  const { instanceId, signingIn } = instance;
  const { request, clear } = change;
  const accepted = request?.status === "accepted" ? request.action.type : undefined;

  const closeRename = () => {
    setRenaming(false);
    // The button is back once this has rendered.
    requestAnimationFrame(() => renameButton.current?.focus());
  };
  useEffect(() => { if (accepted === "rename") closeRename(); }, [accepted]);

  // A sign-out is accepted when it starts, and ends the tabs first, each of
  // which brings a new view. It is over when the login is gone or the machine
  // says why it is not; then its answer must not stay and come back later.
  const ending = accepted === "sign_out" || accepted === "delete";
  const ended = ending && (
    (accepted === "sign_out" && instance.state === "signed_out")
    // Before the next view, a failure is still the one of an earlier attempt.
    || (Boolean(instance.failure) && !change.awaitingReport));
  useEffect(() => { if (ended) clear(); }, [clear, ended]);
  const shown = change.outcome && (change.outcome.error || change.pending || change.awaitingReport || (ending && !ended))
    ? change.outcome
    : undefined;

  const account = codexAccountText(instance.account);
  const usage = instance.state === "signed_in" ? codexUsageText(instance.limits) : undefined;
  return (
    <li className="py-3 first:pt-0 last:pb-0" data-codex-instance={instanceId}>
      {renaming && instance.canRename ? (
        <NameForm
          label={`New name for ${instance.name}`}
          initial={instance.name}
          submitLabel="Rename"
          busy={change.pending}
          error={change.outcome?.error ? change.outcome.text : undefined}
          onSubmit={(name) => change.send({ type: "rename", instance_id: instanceId, name })}
          onCancel={() => { if (!change.pending) clear(); closeRename(); }}
        />
      ) : (
        <>
          <p className="break-words text-base font-medium text-gray-900 dark:text-gray-100 md:text-sm">{instance.name}</p>
          <p className={`break-words ${codexMuted}`}>
            {codexInstanceStateText(instance)}
            {" · "}
            {codexRunningTabsText(instance.runningTabs)}
          </p>
          {account && <p className={`break-words ${codexMuted}`}>{account}</p>}
          {usage && <p className={`break-words ${codexMuted}`}>{usage}</p>}
          {instance.failure && <p role="alert" className={`mt-1 break-words ${codexError}`}>{instance.failure}</p>}
          <div className="mt-2 flex flex-wrap gap-2 empty:hidden">
            {instance.canSignIn && (
              <button type="button" className={codexPrimaryButton} disabled={change.pending} aria-label={`Sign in to ${instance.name}`} onClick={onSignIn}>
                Sign in
              </button>
            )}
            {signingIn?.mine && (
              <button type="button" className={codexPrimaryButton} aria-label={`Continue signing in to ${instance.name}`} onClick={onSignIn}>
                Continue sign-in
              </button>
            )}
            {instance.canCancel && (
              <button
                type="button"
                className={codexButton}
                disabled={change.pending}
                aria-label={`Cancel the sign-in to ${instance.name}`}
                onClick={() => change.send({ type: "cancel_sign_in", instance_id: instanceId })}
              >
                Cancel sign-in
              </button>
            )}
            {instance.canRename && (
              <button
                ref={renameButton}
                type="button"
                className={codexButton}
                disabled={change.pending}
                aria-label={`Rename ${instance.name}`}
                onClick={() => { clear(); setRenaming(true); }}
              >
                Rename
              </button>
            )}
            {instance.canSignOut && (
              <button
                type="button"
                className={codexButton}
                disabled={change.pending}
                aria-label={`Sign out ${instance.name}`}
                onClick={() => requestConfirm(confirmation(codexSignOutConfirmation(instance, hostname), () =>
                  change.send({ type: "sign_out", instance_id: instanceId })))}
              >
                Sign out
              </button>
            )}
            {instance.canDelete && (
              <button
                type="button"
                className={codexDangerButton}
                disabled={change.pending}
                aria-label={`Delete ${instance.name}`}
                onClick={() => requestConfirm(confirmation(codexDeleteConfirmation(instance, hostname), () =>
                  change.send({ type: "delete", instance_id: instanceId })))}
              >
                Delete
              </button>
            )}
          </div>
          {shown && <p role={shown.error ? "alert" : "status"} className={`mt-2 break-words ${shown.error ? codexError : codexMuted}`}>{shown.text}</p>}
        </>
      )}
    </li>
  );
}

function AddLogin({ machineId, sessionId, hostname, slot, startOpen }: {
  machineId: string;
  sessionId?: string | null;
  hostname: string;
  slot: CodexRequestSlot;
  startOpen: boolean;
}) {
  const change = useCodexInstanceRequest(machineId, sessionId, hostname, slot);
  const [open, setOpen] = useState(startOpen && !change.request);
  const addButton = useRef<HTMLButtonElement | null>(null);
  const added = change.request?.status === "accepted";
  const close = () => {
    setOpen(false);
    requestAnimationFrame(() => addButton.current?.focus());
  };
  useEffect(() => { if (added) close(); }, [added]);
  const shown = change.outcome && (change.outcome.error || change.pending || change.awaitingReport) ? change.outcome : undefined;

  if (open) {
    return (
      <NameForm
        label="Name for the new login"
        initial=""
        submitLabel="Add"
        busy={change.pending}
        error={change.outcome?.error ? change.outcome.text : undefined}
        onSubmit={(name) => change.send({ type: "add", name })}
        // One already sent is still followed: its answer is shown below.
        onCancel={() => { if (!change.pending) change.clear(); close(); }}
      />
    );
  }
  return (
    <div>
      <button ref={addButton} type="button" className={codexButton} disabled={change.pending} onClick={() => { change.clear(); setOpen(true); }}>
        Add a login
      </button>
      {shown && <p role={shown.error ? "alert" : "status"} className={`mt-2 break-words ${shown.error ? codexError : codexMuted}`}>{shown.text}</p>}
    </div>
  );
}

/** One name, checked here so an obvious mistake is not sent. */
function NameForm({ label, initial, submitLabel, busy, error, onSubmit, onCancel }: {
  label: string;
  initial: string;
  submitLabel: string;
  busy: boolean;
  /** Why the last one was refused or not confirmed. */
  error?: string;
  onSubmit: (name: string) => void;
  onCancel: () => void;
}) {
  const id = useId();
  const [typed, setTyped] = useState(initial);
  const [mistake, setMistake] = useState<string | null>(null);
  const problem = mistake ?? error;
  return (
    <form
      onSubmit={(event) => {
        event.preventDefault();
        if (busy) return;
        const { name, error: refused } = normalizeCodexInstanceName(typed);
        setMistake(refused ?? null);
        if (name !== undefined) onSubmit(name);
      }}
      onKeyDown={(event) => {
        if (event.key !== "Escape") return;
        // Only the form closes, not the dialog or the menu around it.
        event.preventDefault();
        event.stopPropagation();
        event.nativeEvent.stopImmediatePropagation();
        onCancel();
      }}
    >
      <label htmlFor={id} className="block break-words text-sm font-medium text-gray-900 dark:text-gray-100 md:text-xs">{label}</label>
      <div className="mt-1 flex flex-wrap gap-2">
        <input
          id={id}
          value={typed}
          autoFocus
          autoComplete="off"
          aria-invalid={problem ? true : undefined}
          aria-describedby={problem ? `${id}-problem` : undefined}
          onChange={(event) => { setTyped(event.target.value); setMistake(null); }}
          className={`${codexField} basis-48 grow`}
        />
        <button type="submit" className={codexPrimaryButton} disabled={busy}>{busy ? "Sending…" : submitLabel}</button>
        <button type="button" className={codexButton} onClick={onCancel}>Cancel</button>
      </div>
      {problem && <p id={`${id}-problem`} role="alert" className={`mt-1 break-words ${codexError}`}>{problem}</p>}
    </form>
  );
}
