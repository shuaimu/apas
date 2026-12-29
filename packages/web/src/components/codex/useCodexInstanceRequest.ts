"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import type { CodexInstanceAction } from "@apas/protocol";
import { codexMachineView, codexRequestText, type CodexInstanceRequest } from "@/lib/codexInstances";
import { useStore } from "@/lib/store";

export interface CodexInstanceRequestState {
  /** Ask for one change. Returns whether it was sent. */
  send: (action: CodexInstanceAction) => boolean;
  /** The last change asked for here, as far as its answer is known. */
  request?: CodexInstanceRequest;
  /** Its receipt has not come yet. */
  pending: boolean;
  /** What became of it, in one line. */
  outcome?: { text: string; error: boolean };
  /** The machine accepted it, and has not sent a view since: what is on the
   *  screen is still from before. */
  awaitingReport: boolean;
  clear: () => void;
}

/** Where a control keeps the id of its last request when it can disappear
 *  before the answer is read: a new connection starts without views, so the
 *  rows of a list go away for a moment. Whoever owns the slot dismisses the
 *  request in the end. */
export interface CodexRequestSlot {
  requestId: string | null;
  setRequestId: (requestId: string | null) => void;
}

/**
 * One control's changes to a machine's Codex instances. It follows the last
 * change this control asked for; another one replaces it. Nothing is ever
 * sent again by itself.
 */
export function useCodexInstanceRequest(
  machineId: string,
  sessionId: string | null | undefined,
  hostname: string,
  slot?: CodexRequestSlot,
): CodexInstanceRequestState {
  const changeCodexInstance = useStore((state) => state.changeCodexInstance);
  const dismiss = useStore((state) => state.dismissCodexInstanceRequest);
  const [ownRequestId, setOwnRequestId] = useState<string | null>(null);
  const requestId = slot ? slot.requestId : ownRequestId;
  const setRequestId = slot ? slot.setRequestId : setOwnRequestId;
  const [sendError, setSendError] = useState<string | null>(null);
  const request = useStore((state) => requestId ? state.codexInstanceRequests[requestId] : undefined);
  const revision = useStore((state) => codexMachineView(state.codexInstances, machineId)?.revision);

  // An answered request is of no use once nothing shows it.
  const lastId = useRef<string | null>(null);
  useEffect(() => { lastId.current = ownRequestId; }, [ownRequestId]);
  useEffect(() => () => { if (lastId.current) dismiss(lastId.current); }, [dismiss]);

  const clear = useCallback(() => {
    if (requestId) dismiss(requestId);
    setRequestId(null);
    setSendError(null);
  }, [dismiss, requestId, setRequestId]);

  const send = useCallback((action: CodexInstanceAction) => {
    clear();
    const result = changeCodexInstance(machineId, sessionId, action);
    if (!result.success || !result.requestId) {
      setSendError(result.error ?? "The change could not be sent.");
      return false;
    }
    setRequestId(result.requestId);
    return true;
  }, [changeCodexInstance, clear, machineId, sessionId, setRequestId]);

  return {
    send,
    request,
    pending: request?.status === "pending",
    outcome: sendError
      ? { text: sendError, error: true }
      : request
        ? { text: codexRequestText(request, hostname), error: request.status === "refused" || request.status === "unconfirmed" }
        : undefined,
    awaitingReport: request?.status === "accepted" && request.revisionAtAnswer === revision,
    clear,
  };
}
