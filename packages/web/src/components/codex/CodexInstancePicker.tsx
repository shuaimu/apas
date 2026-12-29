"use client";

import { useId, useState } from "react";
import {
  codexLoginChoices,
  codexMachineOfflineText,
  codexMachineTooOldText,
  codexNoViewText,
  CODEX_NO_ACCESS_TEXT,
  lastUsedCodexLogin,
  preselectedCodexLogin,
  rememberCodexLogin,
  type CodexMachineView,
} from "@/lib/codexInstances";
import { NOTHING_SENT_TEXT } from "@/lib/projectOpenState";
import { useStore } from "@/lib/store";
import { codexButton, codexMuted, codexPrimaryButton } from "./CodexDialog";
import { CodexInstancesDialog } from "./CodexInstancesPanel";
import { CodexSignInFlow } from "./CodexSignInFlow";

export interface CodexInstancePickerProps {
  /** The machine that will run the tab. Give the picker this as its `key`
   *  too: a choice means something on one machine only. */
  machineId: string;
  /** The session the tab is added to. */
  sessionId: string | null;
  hostname: string;
  /** Create the tab on this login: an instance's id, or undefined for the
   *  machine's Default login. Pass it to `addPane` as it is. */
  onCreate: (codexInstance: string | undefined) => void;
  /** Back to the choice of provider. */
  onBack?: () => void;
}

/**
 * The login step of a new Codex tab, for the `+` menu and the phone's Add
 * agent sheet. Show it when `codexLoginStepNeeded`; otherwise choosing Codex
 * creates the tab at once.
 *
 * It never falls back: when the chosen login stops being usable while this is
 * open, nothing is chosen until the person picks again.
 */
export function CodexInstancePicker({ machineId, sessionId, hostname, onCreate, onBack }: CodexInstancePickerProps) {
  const entry = useStore((state) => state.codexInstances[machineId]);
  const connected = useStore((state) => state.connected);
  const userId = useStore((state) => state.userId);
  const unavailable = !entry
    ? connected ? codexNoViewText(hostname) : NOTHING_SENT_TEXT
    : !entry.accessible
      ? CODEX_NO_ACCESS_TEXT
      : !entry.online
        ? codexMachineOfflineText(hostname)
        : !entry.supported ? codexMachineTooOldText(hostname) : undefined;
  const [managing, setManaging] = useState<"list" | "add" | null>(null);
  const [signingInTo, setSigningInTo] = useState<string | null>(null);
  // Kept here, so that a view that is gone for a moment, as after a lost
  // connection, does not forget what the person chose.
  const [picked, setPicked] = useState<string | null>(null);
  const [awaiting, setAwaiting] = useState<string | null>(null);
  // Settled when the list first appears: a choice that moved to another login
  // under the person's hand would spend the wrong quota.
  const [preselected, setPreselected] = useState<string | null>(null);
  if (preselected === null && entry?.accessible) {
    setPreselected(preselectedCodexLogin(entry, lastUsedCodexLogin(userId, machineId)));
  }

  return (
    <section aria-label="Codex login" className="px-3 py-2 text-gray-900 dark:text-gray-100">
      <h3 className="text-sm font-semibold md:text-xs">Codex login</h3>
      {unavailable !== undefined || !entry?.accessible ? (
        <>
          <p role="status" className={`mt-1 break-words ${codexMuted}`}>{unavailable}</p>
          {onBack && <button type="button" className={`mt-2 ${codexButton}`} onClick={onBack}>Back</button>}
        </>
      ) : (
        <Choices
          view={entry}
          hostname={hostname}
          picked={picked ?? preselected}
          awaiting={awaiting}
          onPick={(key) => { setPicked(key); setAwaiting(null); }}
          onSignIn={(instanceId) => { setAwaiting(instanceId); setSigningInTo(instanceId); }}
          onManage={setManaging}
          onCreate={(key, codexInstance) => {
            rememberCodexLogin(userId, machineId, key);
            onCreate(codexInstance);
          }}
          onBack={onBack}
        />
      )}
      {managing && (
        <CodexInstancesDialog
          machineId={machineId}
          sessionId={sessionId}
          hostname={hostname}
          startAdding={managing === "add"}
          onClose={() => setManaging(null)}
        />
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
    </section>
  );
}

function Choices({ view, hostname, picked, awaiting, onPick, onSignIn, onManage, onCreate, onBack }: {
  view: CodexMachineView;
  hostname: string;
  /** The person's own pick, else the preselected one. */
  picked: string | null;
  /** The login they went to sign in to here. */
  awaiting: string | null;
  onPick: (key: string) => void;
  onSignIn: (instanceId: string) => void;
  onManage: (mode: "list" | "add") => void;
  onCreate: (key: string, codexInstance: string | undefined) => void;
  onBack?: () => void;
}) {
  const group = useId();
  const choices = codexLoginChoices(view, hostname);
  const signedIn = choices.find((choice) => choice.key === awaiting && choice.usable && choice.instance?.signedInByMe);
  const selected = signedIn ?? choices.find((choice) => choice.key === picked && choice.usable);

  return (
    <>
      <div role="radiogroup" aria-label="Codex login" className="mt-1">
        {choices.map((choice) => {
          const mine = choice.instance?.signingIn?.mine;
          const offersSignIn = !choice.usable && (choice.instance?.canSignIn || mine);
          return (
            <div key={choice.key} className="flex items-start gap-2 py-0.5">
              <label
                className={`flex min-h-11 min-w-0 flex-1 items-start gap-2 rounded px-1 py-1.5 text-sm ${
                  choice.usable ? "cursor-pointer hover:bg-gray-100 dark:hover:bg-gray-700" : "cursor-not-allowed"}`}
              >
                <input
                  type="radio"
                  name={group}
                  value={choice.key}
                  checked={selected?.key === choice.key}
                  disabled={!choice.usable}
                  onChange={() => onPick(choice.key)}
                  className="mt-0.5 h-4 w-4 shrink-0"
                />
                <span className="min-w-0">
                  <span className={`block break-words font-medium ${choice.usable ? "" : "opacity-60"}`}>{choice.name}</span>
                  <span className={`block break-words ${codexMuted}`}>{choice.detail}</span>
                  {choice.usage && <span className={`block break-words ${codexMuted}`}>{choice.usage}</span>}
                </span>
              </label>
              {offersSignIn && (
                <button
                  type="button"
                  className={codexButton}
                  aria-label={mine ? `Continue signing in to ${choice.name}` : `Sign in to ${choice.name}`}
                  onClick={() => onSignIn(choice.key)}
                >
                  {mine ? "Continue" : "Sign in"}
                </button>
              )}
            </div>
          );
        })}
      </div>
      {!selected && <p role="status" className={`mt-1 ${codexMuted}`}>The chosen login cannot be used now. Choose one.</p>}
      <div className="mt-2 flex flex-wrap gap-2">
        <button
          type="button"
          className={codexPrimaryButton}
          disabled={!selected}
          onClick={() => { if (selected) onCreate(selected.key, selected.codexInstance); }}
        >
          Create tab
        </button>
        {onBack && <button type="button" className={codexButton} onClick={onBack}>Back</button>}
        {view.canAdd && <button type="button" className={codexButton} onClick={() => onManage("add")}>Add a login</button>}
        <button type="button" className={codexButton} onClick={() => onManage("list")}>Manage logins</button>
      </div>
    </>
  );
}
