import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { act } from "@testing-library/react";
import { expect, vi, type Mock } from "vitest";
import { validateClientMessage } from "@apas/protocol";
import { handleServerMessage, useStore } from "@/lib/store";
import { CODEX_INSTANCES_CAPABILITY } from "@/lib/codexInstances";

/**
 * What the Codex login screens' tests share: the real store with a stub
 * socket, fed with the protocol's golden view. Used by tests only.
 */

export const SID = "20000000-0000-4000-8000-000000000001";
export const MACHINE = "50000000-0000-4000-8000-000000000002";
export const USER = "10000000-0000-4000-8000-000000000001";
export const HOST = "zoo-005";
/** The golden view's instances: signed in by a colleague, signed out, and one
 *  this person is signing in to. */
export const TEAM = "0a1b2c3d4e5f";
export const SPARE = "1b2c3d4e5f6a";
export const MINE = "2c3d4e5f6a7b";

export type Raw = Record<string, unknown>;
const GOLDEN = readFileSync(resolve(__dirname, "../../../../protocol/fixtures/server-codex-instances.json"), "utf8");
const initialStore = useStore.getInitialState();
let socket: { readyState: number; send: Mock; close: Mock };

/** A connected page of a server that knows Codex instances, without a view. */
export function connect() {
  localStorage.clear();
  sessionStorage.clear();
  socket = { readyState: WebSocket.OPEN, send: vi.fn(), close: vi.fn() };
  useStore.setState(initialStore, true);
  useStore.setState({
    ws: socket as unknown as WebSocket,
    connected: true,
    userId: USER,
    negotiatedCapabilities: new Set([CODEX_INSTANCES_CAPABILITY]),
  });
}

export function goOffline() {
  socket.readyState = WebSocket.CLOSED;
  act(() => useStore.setState({ connected: false }));
}

export function deliver(message: Raw) {
  act(() => handleServerMessage(message, useStore.setState, useStore.getState));
}

/** Send the golden view, changed as the test needs it. */
export function sendView(change?: (view: Raw, instances: Record<string, Raw>) => void) {
  const frame = JSON.parse(GOLDEN) as Raw;
  const view = frame.view as Raw;
  const instances = view.instances as Raw[];
  change?.(view, Object.fromEntries(instances.map((instance) => [instance.instance_id, instance])));
  deliver(frame);
}

export function sendNoAccess() {
  deliver({ type: "codex_instances", machine_id: MACHINE, view: { accessible: false, online: false, supported: false, is_owner: false, can_add: false, instances: [] } });
}

/** The changes sent so far, each checked against the server's schema. */
export function sentChanges(): Raw[] {
  return socket.send.mock.calls
    .map(([raw]) => JSON.parse(String(raw)) as Raw)
    .filter((frame) => frame.type === "change_codex_instance")
    .map((frame) => {
      expect(validateClientMessage(frame).valid, JSON.stringify(frame)).toBe(true);
      return frame;
    });
}

export function answerLast(overrides: Raw = {}) {
  const last = sentChanges().at(-1);
  deliver({ type: "codex_instance_receipt", machine_id: MACHINE, request_id: last?.request_id, accepted: true, ...overrides });
}

/** Stand in for `matchMedia`, which jsdom lacks. */
export function setPhone(phone: boolean) {
  document.documentElement.classList.toggle("touch-layout", phone);
}
