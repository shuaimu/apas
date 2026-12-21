import { useCallback, useEffect, useState } from "react";
import { useStore } from "@/lib/store";

export interface Host {
  host: string;
  connection: string;
  name: string;
}
export interface Model {
  id: string;
  api: string;
  model: string;
  revision: string;
}
export interface AppSummary {
  id: string;
  name: string;
  updated: string;
  current: number | null;
  revision: number;
  active: string | null;
}
export interface Library {
  models: Model[];
  apps: AppSummary[];
  repositories: string[];
  githubRevision?: string;
  outputLimit: number;
}
export interface Run {
  id: string;
  prompt: string;
  provider: string;
  model?: string;
  state: "building" | "failed" | "ready" | "stopped" | "interrupted";
  attempt: number;
  attempts: number;
  started: string;
  version?: number;
  usage: { input: number | null; output: number | null }[];
  events: { time: string; message: string }[];
}
interface Version {
  number: number;
  summary: string;
  run: string;
  created: string;
  base: number | null;
}
export interface Publication {
  version: number;
  repository: string;
  branch: string;
  state: "publishing" | "published" | "uncertain";
  url: string | null;
}
export interface AppDetail extends AppSummary {
  brief: string;
  versions: Version[];
  runs: Run[];
  more: boolean;
  publications: Publication[];
  deployment: { version: number; id: string } | null;
}
export interface Preview extends Version {
  html: string;
  data: object;
  dataRevision: number;
  readOnly: boolean;
  proof: { label: string; width: number; height: number; image: string | null; results: string[] }[];
  source: {
    tsx: string;
    css: string;
    seed: object;
    requirements: string;
    checks: { name: string; steps: { type: string; label?: string; value?: string }[] }[];
  };
}
export const appHref = (host: string, id?: string) =>
  "/code/apps?host=" + encodeURIComponent(host) + (id ? "&app=" + encodeURIComponent(id) : "");
const base = (process.env.NEXT_PUBLIC_API_URL || "https://apas.mpaxos.com").replace(/\/$/, "") + "/projects/apps";

export function message(error: unknown) {
  return error instanceof Error ? error.message : "Could not reach the app host.";
}

async function send<T>(connection: string | null, command?: object, signal?: AbortSignal): Promise<T> {
  const { token, userId } = useStore.getState();
  if (!token || !userId) throw new Error("Sign in to use Apps.");
  const controller = new AbortController();
  const cancel = () => controller.abort();
  const timer = setTimeout(cancel, 45000);
  signal?.addEventListener("abort", cancel, { once: true });
  try {
    const response = await fetch(base + (connection ? "/" + encodeURIComponent(connection) : ""), {
      method: command ? "POST" : "GET",
      cache: "no-store",
      redirect: "error",
      signal: controller.signal,
      headers: { Authorization: "Bearer " + token, ...(command ? { "Content-Type": "application/json" } : {}) },
      body: command ? JSON.stringify(command) : undefined,
    });
    const body = await response.json().catch(() => null);
    const current = useStore.getState();
    if (token !== current.token || userId !== current.userId) throw new Error("Account changed.");
    if (response.status === 401 || response.status === 403) {
      current.logout();
      throw new Error("Access changed. Sign in again.");
    }
    if (!response.ok || !body) throw new Error(body?.error || "Apps unavailable. Check the server and refresh.");
    if (!command) {
      if (!Array.isArray(body)) throw new Error("Update the APAS server to use Apps.");
      return body as T;
    }
    if (body.ok !== true) throw new Error(body.error || "The app host did not confirm this action. Refresh Apps.");
    return body.value as T;
  } catch (error) {
    if (error instanceof TypeError || controller.signal.aborted) {
      throw new Error("Connection lost. Refresh to check the result before trying again.");
    }
    throw error;
  } finally {
    clearTimeout(timer);
    signal?.removeEventListener("abort", cancel);
  }
}

export function appAction<T>(host: Pick<Host, "connection">, command: object) {
  return send<T>(host.connection, command);
}

type Read =
  | { action: "list" }
  | { action: "get"; id: string; page?: number }
  | { action: "preview"; id: string; version: number };
type Query = { host: Host; command: Read; current?: number | null } | "hosts" | null;

// Only the four read operations may be polled. A changed connection or request
// invalidates the old result synchronously, even while its fetch is settling.
export function useAppQuery<T>(query: Query, interval = 0) {
  const key = query && JSON.stringify(query);
  const [refresh, setRefresh] = useState(0);
  const [state, set] = useState<{ key: string; value?: T; error?: string }>();
  const reload = useCallback(() => setRefresh((n) => n + 1), []);
  useEffect(() => {
    if (!key) return;
    const target = JSON.parse(key) as NonNullable<Query>;
    const controller = new AbortController();
    let timer: ReturnType<typeof setTimeout>;
    async function load() {
      if (!key || controller.signal.aborted) return;
      try {
        const value =
          target === "hosts"
            ? await send<T>(null, undefined, controller.signal)
            : await send<T>(target.host.connection, target.command, controller.signal);
        if (!controller.signal.aborted) set({ key, value });
      } catch (error) {
        if (!controller.signal.aborted) set({ key, error: message(error) });
      }
      if (interval && !controller.signal.aborted) timer = setTimeout(load, interval);
    }
    void load();
    return () => {
      controller.abort();
      clearTimeout(timer);
    };
  }, [key, refresh, interval]);
  return {
    value: state?.key === key ? state.value : undefined,
    error: state?.key === key ? state.error : undefined,
    reload,
  };
}
