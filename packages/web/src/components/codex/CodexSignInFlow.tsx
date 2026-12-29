"use client";

import { useEffect, useRef, useState, type ReactNode } from "react";
import {
  codexAccountText,
  codexCodeExpiryText,
  codexInstanceStateText,
  codexMachineOfflineText,
  codexNoViewText,
  codexSignInNotice,
  CODEX_CODE_NOTES,
  CODEX_NO_ACCESS_TEXT,
  type CodexDeviceCode,
  type CodexInstance,
  type CodexMachineView,
} from "@/lib/codexInstances";
import { NOTHING_SENT_TEXT } from "@/lib/projectOpenState";
import { useStore } from "@/lib/store";
import { codexButton, codexDangerButton, CodexDialog, codexError, codexMuted, codexPrimaryButton } from "./CodexDialog";
import { copyText } from "./copyText";
import { useCodexInstanceRequest, type CodexInstanceRequestState } from "./useCodexInstanceRequest";

export interface CodexSignInFlowProps {
  machineId: string;
  /** The session through which this person reaches the machine. Someone with a
   *  project share only must name one; leave it out on the Machines page. */
  sessionId?: string | null;
  instanceId: string;
  hostname: string;
  /** Closing never stops a sign-in: it goes on at the machine. */
  onClose: () => void;
}

/**
 * Sign in to one named Codex instance: the notice, the code, the result.
 * Render it while it is open.
 *
 * Everything but the last request comes from the machine's view in the store,
 * so a sign-in under way is taken up where it is: after a lost connection, a
 * reload, or when this is opened again. Asking for a code is possible only
 * from the notice.
 */
export function CodexSignInFlow({ machineId, sessionId, instanceId, hostname, onClose }: CodexSignInFlowProps) {
  const entry = useStore((state) => state.codexInstances[machineId]);
  const connected = useStore((state) => state.connected);
  const change = useCodexInstanceRequest(machineId, sessionId, hostname);
  const instance = entry?.accessible
    ? entry.instances.find((candidate) => candidate.instanceId === instanceId)
    : undefined;

  // A cancelled sign-in is finished with. Without this the notice would come
  // back, as if there were something to confirm.
  const cancelled = change.request?.action.type === "cancel_sign_in" && change.request.status === "accepted";
  const close = useRef(onClose);
  useEffect(() => { close.current = onClose; }, [onClose]);
  useEffect(() => { if (cancelled) close.current(); }, [cancelled]);

  const title = instance ? `Sign in to Codex on ${hostname}` : "Codex login";
  return (
    <CodexDialog title={title} onClose={onClose}>
      {!entry ? (
        <Message onClose={onClose}>{connected ? codexNoViewText(hostname) : NOTHING_SENT_TEXT}</Message>
      ) : !entry.accessible ? (
        <Message onClose={onClose}>{CODEX_NO_ACCESS_TEXT}</Message>
      ) : !instance ? (
        <Message onClose={onClose}>{`This Codex login is no longer on ${hostname}.`}</Message>
      ) : (
        <Steps view={entry} instance={instance} hostname={hostname} change={change} onClose={onClose} />
      )}
    </CodexDialog>
  );
}

function Message({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  return (
    <>
      <p role="status" className="break-words text-sm">{children}</p>
      <div className="mt-4 flex justify-end">
        <button type="button" className={codexButton} onClick={onClose}>Close</button>
      </div>
    </>
  );
}

function Steps({ view, instance, hostname, change, onClose }: {
  view: CodexMachineView;
  instance: CodexInstance;
  hostname: string;
  change: CodexInstanceRequestState;
  onClose: () => void;
}) {
  const { signingIn } = instance;
  const asked = change.request?.action.type === "sign_in" && (change.pending || change.awaitingReport);
  const error = change.outcome?.error ? change.outcome.text : undefined;
  const cancelButton = instance.canCancel && (
    <button
      type="button"
      className={codexDangerButton}
      disabled={change.pending}
      onClick={() => change.send({ type: "cancel_sign_in", instance_id: instance.instanceId })}
    >
      Cancel sign-in
    </button>
  );

  if (signingIn) {
    return (
      <>
        {!view.online && <p role="status" className={`mb-3 ${codexMuted}`}>{codexMachineOfflineText(hostname)}</p>}
        {signingIn.code ? (
          <CodeStep code={signingIn.code} hostname={hostname} />
        ) : signingIn.codeRefused ? (
          <p role="alert" className={codexError}>
            {`What ${hostname} sent is not a code for OpenAI's sign-in page, so it is not shown. Cancel this sign-in.`}
          </p>
        ) : (
          <p role="status" className="break-words text-sm">
            {signingIn.mine
              ? `Asking OpenAI for a code from ${hostname}. This can take a minute.`
              : `Someone else is signing in to "${instance.name}" now.`}
          </p>
        )}
        {error && <p role="alert" className={`mt-3 ${codexError}`}>{error}</p>}
        <div className="mt-4 flex flex-wrap justify-end gap-2">
          {cancelButton}
          <button type="button" className={codexButton} onClick={onClose}>Close</button>
        </div>
      </>
    );
  }

  if (instance.state === "signed_in") {
    const account = codexAccountText(instance.account);
    return (
      <>
        <p role="status" className="break-words text-sm">
          {instance.signedInByMe
            ? `You are signed in to "${instance.name}" on ${hostname}.`
            : `"${instance.name}": ${codexInstanceStateText(instance)}.`}
        </p>
        {account && <p className={`mt-1 break-words ${codexMuted}`}>{account}</p>}
        <div className="mt-4 flex justify-end">
          <button type="button" className={codexPrimaryButton} onClick={onClose}>Done</button>
        </div>
      </>
    );
  }

  if (asked) {
    return (
      <>
        <p role="status" className="break-words text-sm">{change.outcome?.text}</p>
        <div className="mt-4 flex justify-end">
          <button type="button" className={codexButton} onClick={onClose}>Close</button>
        </div>
      </>
    );
  }

  return <NoticeStep view={view} instance={instance} hostname={hostname} error={error} change={change} onClose={onClose} />;
}

/** What a sign-in means. The only place a code can be asked for. */
function NoticeStep({ view, instance, hostname, error, change, onClose }: {
  view: CodexMachineView;
  instance: CodexInstance;
  hostname: string;
  error?: string;
  change: CodexInstanceRequestState;
  onClose: () => void;
}) {
  // The last attempt's failure, as the machine reported it to the person who
  // made it, unless a newer answer says something else.
  const problem = error ?? instance.failure;
  if (!instance.canSignIn) {
    return (
      <>
        {problem && <p role="alert" className={`mb-3 break-words ${codexError}`}>{problem}</p>}
        <Message onClose={onClose}>
          {view.online ? `You cannot sign in to "${instance.name}" now.` : codexMachineOfflineText(hostname)}
        </Message>
      </>
    );
  }
  const notice = codexSignInNotice({
    hostname,
    instanceName: instance.name,
    isOwner: view.isOwner,
    ownerEmail: view.ownerEmail,
  });
  return (
    <>
      {problem && (
        <p role="alert" className={`mb-3 break-words rounded border border-red-200 bg-red-50 p-2 dark:border-red-900 dark:bg-red-950/30 ${codexError}`}>
          {problem}
        </p>
      )}
      <p className="break-words text-sm">{notice.intro}</p>
      <ul className="mt-3 list-disc space-y-2 pl-5 text-sm">
        {notice.points.map((point) => (
          <li key={point.text} className="break-words">
            {point.text}
            {point.link && (
              <>
                {" "}
                <a href={point.link.href} target="_blank" rel="noopener noreferrer" className="text-blue-700 underline dark:text-blue-300">
                  {point.link.label}
                </a>
              </>
            )}
          </li>
        ))}
      </ul>
      <div className="mt-4 flex flex-wrap justify-end gap-2">
        <button type="button" className={codexButton} onClick={onClose}>Cancel</button>
        <button
          type="button"
          className={codexPrimaryButton}
          onClick={() => change.send({ type: "sign_in", instance_id: instance.instanceId, notice: notice.version })}
        >
          {notice.confirmLabel}
        </button>
      </div>
    </>
  );
}

function CodeStep({ code, hostname }: { code: CodexDeviceCode; hostname: string }) {
  const [copied, setCopied] = useState<boolean | null>(null);
  const [now, setNow] = useState(() => Date.now());
  // Render once more when the code runs out.
  useEffect(() => {
    const left = Date.parse(code.expiresAt) - Date.now();
    if (!(left > 0) || left > 86_400_000) return;
    const timer = setTimeout(() => setNow(Date.now()), left + 1);
    return () => clearTimeout(timer);
  }, [code.expiresAt]);
  const copy = () => { void copyText(code.userCode).then(setCopied); };

  return (
    <div className="space-y-4 text-sm">
      <div>
        <p>1. Open OpenAI&apos;s sign-in page.</p>
        {/* A link and not a scripted window: a popup blocker or an installed
            app on a phone refuses the latter. */}
        <a
          href={code.verificationUrl}
          target="_blank"
          rel="noopener noreferrer"
          onClick={copy}
          className={`mt-2 ${codexPrimaryButton}`}
        >
          Copy code and open page
        </a>
      </div>
      <div>
        <p>2. Enter this code.</p>
        <div className="mt-2 flex flex-wrap items-center gap-3">
          <code
            aria-label="Sign-in code"
            className="select-all break-all rounded border border-gray-300 bg-gray-50 px-3 py-2 font-mono text-2xl font-semibold tracking-wider dark:border-gray-600 dark:bg-gray-900"
          >
            {code.userCode}
          </code>
          <button type="button" className={codexButton} onClick={copy}>Copy code</button>
        </div>
        <p role="status" className={`mt-1 min-h-5 ${codexMuted}`}>
          {copied === null ? "" : copied ? "Copied." : "The browser did not allow the copy. Select the code and copy it."}
        </p>
      </div>
      <p className="break-words">{codexCodeExpiryText(code, hostname, now)}</p>
      <div className={`space-y-1 ${codexMuted}`}>
        {CODEX_CODE_NOTES.map((note) => <p key={note}>{note}</p>)}
      </div>
    </div>
  );
}
