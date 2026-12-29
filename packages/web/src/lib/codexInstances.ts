import type { CodexInstanceAction } from "@apas/protocol";
import { formatAutopilotTime } from "./autopilot";
import type { PaneConfig, UsageLimits } from "./store";
import {
  activeUsageLimit,
  formatUsagePercent,
  parseUsageLimits,
  usageLimitedLabel,
  usageLimitResetLabel,
} from "./usageLimitStatus";

/**
 * Named Codex instances: several Codex logins on one machine. People see them
 * as "Codex logins"; the code says `codexInstance`, because a *project
 * instance* is something else (one machine's runtime of a project).
 *
 * The machine's daemon owns the list. The server sends each person their own
 * view of it (`codex_instances`), one frame per machine, always whole. The
 * page holds the views in memory only: they carry names, emails and, for the
 * person who started a sign-in, a one-time code. What it may offer comes from
 * the flags in the view, never from a role worked out here, and the server
 * decides every request again.
 *
 * Three things must not be confused: no view received yet (no entry), no
 * access to the machine (`accessible: false`), and a machine without named
 * instances (an empty list).
 *
 * The Rust statement of the contract is `crates/shared/src/codex_instances.rs`;
 * the design is `openspec/changes/add-named-codex-instances/design.md`.
 */

/** Mirrors `shared::CODEX_INSTANCES_CAPABILITY`. Advertised in `authenticate`;
 *  a server that does not echo it offers the Default login only. */
export const CODEX_INSTANCES_CAPABILITY = "codex_instances_v1";
/** Mirrors `shared::CODEX_INSTANCE_NAME_MAX_CHARS`. */
export const CODEX_INSTANCE_NAME_MAX_CHARS = 40;
/** Mirrors `shared::CODEX_SIGN_IN_NOTICE_VERSION`: the version of the text in
 *  `codexSignInNotice`. The server refuses any other, so change the text and
 *  both numbers together. */
export const CODEX_SIGN_IN_NOTICE_VERSION = 1;
/** Mirrors `shared::CODEX_VERIFICATION_URL_PREFIX`. */
export const CODEX_VERIFICATION_URL_PREFIX = "https://auth.openai.com/";
export const OPENAI_TERMS_URL = "https://openai.com/policies/terms-of-use/";

export type CodexSignInState = "signed_out" | "signed_in" | "unknown";

/** OpenAI's page and the one-time code to type there. Memory only: never in
 *  storage, a log or an error text. */
export interface CodexDeviceCode {
  verificationUrl: string;
  userCode: string;
  expiresAt: string;
}

export interface CodexSigningIn {
  /** This person started it. */
  mine: boolean;
  /** Only on this person's own sign-in, once Codex has answered. */
  code?: CodexDeviceCode;
  /** The server passed on a code this page does not show, because its link is
   *  not on OpenAI's sign-in host or it is incomplete. */
  codeRefused?: boolean;
}

/** One named instance, as this person may see it. */
export interface CodexInstance {
  instanceId: string;
  name: string;
  state: CodexSignInState;
  /** Absent when signed out, and when the person is not known. */
  signedInByEmail?: string;
  signedInByMe: boolean;
  signedInAt?: string;
  /** The ChatGPT account, as Codex reports it. */
  account?: { email?: string; plan?: string };
  limits?: UsageLimits;
  runningTabs: number;
  signingIn?: CodexSigningIn;
  /** Why this person's own last request on it failed, as the machine said it. */
  failure?: string;
  canSignIn: boolean;
  canCancel: boolean;
  canSignOut: boolean;
  canRename: boolean;
  canDelete: boolean;
}

/** A machine this person may use. */
export interface CodexMachineView {
  accessible: true;
  /** The daemon is connected. While it is not, the list is the last one it
   *  reported and the server refuses every change. */
  online: boolean;
  /** The daemon knows named instances. An older one offers Default only. */
  supported: boolean;
  isOwner: boolean;
  ownerEmail?: string;
  /** Why the machine cannot keep named instances. Shown as it is. */
  unavailableReason?: string;
  canAdd: boolean;
  instances: CodexInstance[];
  /** Set by the store, counting up over all machines: which frame this is. An
   *  answer to a request is followed by a frame that shows its outcome. */
  revision: number;
}

/** What the page knows of one machine. `accessible: false` is a machine this
 *  person may no longer use, and holds nothing else. */
export type CodexMachineEntry = CodexMachineView | { accessible: false };

/** By machine id. A machine without an entry has sent no view. */
export type CodexInstancesByMachine = Record<string, CodexMachineEntry>;

/** One change asked for, until its receipt and a little after. Sent once. */
export interface CodexInstanceRequest {
  requestId: string;
  machineId: string;
  action: CodexInstanceAction;
  status: "pending" | "accepted" | "refused" | "unconfirmed";
  /** Why it was refused. */
  reason?: string;
  /** Why it is not confirmed. */
  cause?: "timeout" | "connection";
  /** The instance it was about; for an accepted `add`, the new one. */
  instanceId?: string;
  /** The revision of the machine's view when the receipt arrived. While the
   *  view still has it, the outcome has not been reported yet. */
  revisionAtAnswer?: number;
  sentAt: number;
}

// ---------------------------------------------------------------------------
// Reading a view
// ---------------------------------------------------------------------------

const INSTANCE_ID = /^[0-9a-f]{12}$/;

/** Mirrors `shared::is_codex_instance_id`. */
export function isCodexInstanceId(value: unknown): value is string {
  return typeof value === "string" && INSTANCE_ID.test(value);
}

/** Whether a sign-in link is on OpenAI's sign-in host. The prefix ends the
 *  host with a slash, so no other host, port or user name can follow it. The
 *  daemon and the server refuse any other link too; this page neither shows
 *  nor opens one. */
export function isCodexVerificationUrl(value: unknown): value is string {
  return typeof value === "string" && value.startsWith(CODEX_VERIFICATION_URL_PREFIX);
}

function text(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value : undefined;
}

function record(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown>
    : undefined;
}

function parseSigningIn(raw: unknown): CodexSigningIn | null | undefined {
  if (raw === undefined || raw === null) return undefined;
  const value = record(raw);
  if (!value || typeof value.mine !== "boolean") return null;
  // A code belongs to the person who started the sign-in. The server sends it
  // to nobody else; if it ever did, this page still would not show it.
  if (!value.mine) return { mine: false };
  if (value.code === undefined || value.code === null) return { mine: true };
  const code = record(value.code);
  if (!code || !isCodexVerificationUrl(code.verification_url)
    || !text(code.user_code) || typeof code.expires_at !== "string") {
    return { mine: true, codeRefused: true };
  }
  return {
    mine: true,
    code: {
      verificationUrl: code.verification_url,
      userCode: code.user_code as string,
      expiresAt: code.expires_at,
    },
  };
}

/** One entry of a view, or null when it is malformed. What decides a control
 *  or a state must be there and well-formed; a label or a limit that is not is
 *  left out alone. */
function parseCodexInstance(raw: unknown): CodexInstance | null {
  const value = record(raw);
  if (!value || !isCodexInstanceId(value.instance_id) || !text(value.name)
    || typeof value.state !== "string" || typeof value.signed_in_by_me !== "boolean"
    || typeof value.running_tabs !== "number" || !Number.isInteger(value.running_tabs) || value.running_tabs < 0) {
    return null;
  }
  const flags = [value.can_sign_in, value.can_cancel, value.can_sign_out, value.can_rename, value.can_delete];
  if (flags.some((flag) => typeof flag !== "boolean")) return null;
  const signingIn = parseSigningIn(value.signing_in);
  if (signingIn === null) return null;
  const account = record(value.account);
  const accountEmail = text(account?.email);
  const plan = text(account?.plan);
  return {
    instanceId: value.instance_id,
    name: value.name as string,
    // A state a newer machine added is not usable here.
    state: value.state === "signed_in" || value.state === "signed_out" ? value.state : "unknown",
    signedInByEmail: text(value.signed_in_by_email),
    signedInByMe: value.signed_in_by_me,
    signedInAt: text(value.signed_in_at),
    account: accountEmail || plan ? { email: accountEmail, plan } : undefined,
    limits: record(value.limits) ? parseUsageLimits(value.limits) : undefined,
    runningTabs: value.running_tabs,
    signingIn,
    failure: text(value.failure),
    canSignIn: value.can_sign_in === true,
    canCancel: value.can_cancel === true,
    canSignOut: value.can_sign_out === true,
    canRename: value.can_rename === true,
    canDelete: value.can_delete === true,
  };
}

/**
 * Parse a `codex_instances` frame. Null when it is malformed, and then it
 * changes nothing: a view without a list has not said that there are no
 * instances. A malformed instance is dropped, not the frame. Access that
 * ended is believed whatever the rest of the frame looks like.
 */
export function parseCodexInstancesFrame(
  data: Record<string, unknown>,
): { machineId: string; entry: Omit<CodexMachineView, "revision"> | { accessible: false } } | null {
  const machineId = text(data.machine_id);
  const view = record(data.view);
  if (!machineId || !view) return null;
  if (view.accessible === false) return { machineId, entry: { accessible: false } };
  if (view.accessible !== true || !Array.isArray(view.instances)) return null;
  if ([view.online, view.supported, view.is_owner, view.can_add].some((flag) => typeof flag !== "boolean")) return null;
  const instances: CodexInstance[] = [];
  for (const raw of view.instances as unknown[]) {
    const instance = parseCodexInstance(raw);
    if (instance && !instances.some((known) => known.instanceId === instance.instanceId)) instances.push(instance);
  }
  return {
    machineId,
    entry: {
      accessible: true,
      online: view.online === true,
      supported: view.supported === true,
      isOwner: view.is_owner === true,
      ownerEmail: text(view.owner_email),
      unavailableReason: text(view.unavailable_reason),
      canAdd: view.can_add === true,
      instances,
    },
  };
}

/** The view of a machine this person may use, or undefined: none received, or
 *  no access. A caller that must tell those two apart reads the entry. */
export function codexMachineView(
  machines: CodexInstancesByMachine,
  machineId: string | null | undefined,
): CodexMachineView | undefined {
  const entry = machineId ? machines[machineId] : undefined;
  return entry?.accessible ? entry : undefined;
}

export function findCodexInstance(
  machines: CodexInstancesByMachine,
  machineId: string | null | undefined,
  instanceId: string | null | undefined,
): CodexInstance | undefined {
  if (!instanceId) return undefined;
  return codexMachineView(machines, machineId)?.instances.find((instance) => instance.instanceId === instanceId);
}

/** The named instance a tab runs on, for people who have the view. Undefined
 *  for a Default tab and for one whose name this person may not see. */
export function codexInstanceOfPane(
  machines: CodexInstancesByMachine,
  pane: Pick<PaneConfig, "codex_instance" | "machine_id"> | null | undefined,
): CodexInstance | undefined {
  return pane ? findCodexInstance(machines, pane.machine_id, pane.codex_instance) : undefined;
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

function hasControlCharacter(value: string): boolean {
  // Rust's `char::is_control`: U+0000..U+001F and U+007F..U+009F.
  for (let index = 0; index < value.length; index += 1) {
    const code = value.charCodeAt(index);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}

/**
 * The name to send for what a person typed, trimmed, or why it is refused.
 * The rules and texts of `shared::normalize_codex_instance_name`, made early
 * so an obvious mistake is not sent. The server and the machine check again;
 * only the machine knows whether the name is taken.
 */
export function normalizeCodexInstanceName(typed: string): { name: string; error?: undefined } | { name?: undefined; error: string } {
  // Rust's `trim`, which is not quite JavaScript's.
  const name = typed.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "");
  if (!name) return { error: "Give the Codex login a name." };
  if ([...name].length > CODEX_INSTANCE_NAME_MAX_CHARS) {
    return { error: `A Codex login's name is at most ${CODEX_INSTANCE_NAME_MAX_CHARS} characters.` };
  }
  if (hasControlCharacter(name)) return { error: "A Codex login's name cannot contain control characters." };
  if (name.toLowerCase() === "default") {
    return { error: "\"Default\" is the name of the machine's own Codex login. Choose another name." };
  }
  return { name };
}

// ---------------------------------------------------------------------------
// Texts
// ---------------------------------------------------------------------------

/** The server's one answer for a machine this person may not use. */
export const CODEX_NO_ACCESS_TEXT = "You cannot use Codex instances on this machine.";
/** The two statuses with which a machine stops a tab on a named instance. */
export const CODEX_TAB_SIGNED_OUT_STATUS =
  "This tab's Codex instance is signed out. Sign in to it, then reboot this tab's agent.";
export const CODEX_TAB_DELETED_STATUS =
  "This tab's Codex instance no longer exists on this machine. Close this tab and open a new one.";

export function codexMachineOfflineText(hostname: string): string {
  return `${hostname} is offline. This is the last list it reported, and it cannot be changed now.`;
}

export function codexMachineTooOldText(hostname: string): string {
  return `${hostname} runs an older APAS that cannot keep named Codex logins. Reboot ${hostname} to update it.`;
}

/** The machine has sent no view, which is not the same as having no logins. */
export function codexNoViewText(hostname: string): string {
  return `${hostname} has not reported its Codex logins yet.`;
}

/** "Default" in the login step. */
export function codexDefaultLoginDetail(view: Pick<CodexMachineView, "isOwner" | "ownerEmail">, hostname: string): string {
  if (view.isOwner) return `Your login on ${hostname}`;
  return `${view.ownerEmail ? `${view.ownerEmail}'s` : "The owner's"} login on ${hostname}`;
}

/** Whose login an instance has now. */
export function codexInstanceStateText(instance: CodexInstance): string {
  if (instance.signingIn) return instance.signingIn.mine ? "You are signing in" : "Someone is signing in";
  if (instance.state === "signed_out") return "Signed out";
  if (instance.state === "unknown") return "This page does not know this login's state";
  if (instance.signedInByMe) return "Signed in by you";
  return instance.signedInByEmail ? `Signed in by ${instance.signedInByEmail}` : "Signed in by an unknown person";
}

/** How much of an instance's limit is used, or undefined when no current
 *  number is known. A window that has reset since says nothing any more: an
 *  instance's limits are read only while a tab runs on it. */
export function codexUsageText(limits: UsageLimits | undefined, nowMs: number = Date.now()): string | undefined {
  if (!limits) return undefined;
  const limited = activeUsageLimit(limits, nowMs);
  if (limited) {
    const resets = usageLimitResetLabel(limited, nowMs);
    return resets ? `${usageLimitedLabel(limited)}. ${resets}.` : `${usageLimitedLabel(limited)}.`;
  }
  const parts = ([["5-hour limit", limits.fiveHour], ["weekly limit", limits.sevenDay]] as const).flatMap(([label, window]) => {
    if (!window) return [];
    const reset = window.resetsAt ? Date.parse(window.resetsAt) : NaN;
    if (Number.isFinite(reset) && reset <= nowMs) return [];
    return [`${formatUsagePercent(window.utilization)}% of the ${label} used`];
  });
  return parts.length > 0 ? parts.join(", ") : undefined;
}

/** "Plus" for a plan Codex reports as "plus". */
function planLabel(plan: string): string {
  return plan.charAt(0).toUpperCase() + plan.slice(1);
}

export function codexAccountText(account: CodexInstance["account"]): string | undefined {
  if (!account) return undefined;
  const parts = [account.email, account.plan ? `${planLabel(account.plan)} plan` : undefined].filter(Boolean);
  return parts.length > 0 ? `ChatGPT: ${parts.join(", ")}` : undefined;
}

export function codexRunningTabsText(runningTabs: number): string {
  return runningTabs === 0 ? "No running tabs" : `${runningTabs} running ${runningTabs === 1 ? "tab" : "tabs"}`;
}

function tabsStopText(runningTabs: number, hostname: string): string {
  if (runningTabs === 0) return `No tab on ${hostname} is running on it.`;
  return runningTabs === 1 ? `1 tab on ${hostname} stops.` : `${runningTabs} tabs on ${hostname} stop.`;
}

const END_SESSION_TEXT = "To be sure, also end the session in ChatGPT's security settings.";

export interface CodexConfirmation {
  title: string;
  body: string[];
  confirmLabel: string;
}

export function codexSignOutConfirmation(instance: CodexInstance, hostname: string): CodexConfirmation {
  return {
    title: `Sign out ${instance.name}?`,
    body: [`${tabsStopText(instance.runningTabs, hostname)} ${END_SESSION_TEXT}`],
    confirmLabel: "Sign out",
  };
}

export function codexDeleteConfirmation(instance: CodexInstance, hostname: string): CodexConfirmation {
  const signedOut = instance.state === "signed_out" && !instance.signingIn;
  return {
    title: `Delete ${instance.name}?`,
    body: [
      `${tabsStopText(instance.runningTabs, hostname)} Tabs that use it can then only be closed.`,
      `Its login, settings and Codex's own conversation files are removed from ${hostname}. The history in APAS stays.`,
      ...(signedOut ? [] : [END_SESSION_TEXT]),
    ],
    confirmLabel: "Delete",
  };
}

export interface CodexSignInNotice {
  /** Sent with the request: the text this person was shown. */
  version: number;
  title: string;
  intro: string;
  points: { text: string; link?: { label: string; href: string } }[];
  confirmLabel: string;
}

/**
 * What a person reads before a sign-in (design Decision 8). The words are the
 * owner's: change them only together with `CODEX_SIGN_IN_NOTICE_VERSION` here
 * and in the shared crate.
 */
export function codexSignInNotice({ hostname, instanceName, isOwner, ownerEmail }: {
  hostname: string;
  instanceName: string;
  isOwner: boolean;
  ownerEmail?: string;
}): CodexSignInNotice {
  const stored = isOwner
    ? `Your login is stored in a file on ${hostname}. You own that machine. Any agent running there can read and copy it.`
    : ownerEmail
      ? `Your login is stored in a file on ${hostname}. ${ownerEmail} owns that machine. ${ownerEmail}, and any agent running there, can read and copy it.`
      : `Your login is stored in a file on ${hostname}. Someone else owns that machine. Its owner, and any agent running there, can read and copy it.`;
  const who = isOwner ? "You" : `You or ${ownerEmail ?? "the machine's owner"}`;
  return {
    version: CODEX_SIGN_IN_NOTICE_VERSION,
    title: `Sign in to Codex on ${hostname}`,
    intro: `You will sign in to "${instanceName}" with your own ChatGPT account. Read this first.`,
    points: [
      { text: stored },
      { text: `Everyone who may run tabs on ${hostname} can use this login and spend your Codex quota. APAS does not ask you each time.` },
      { text: "They also see your ChatGPT email and plan, your APAS email, and how much of your limit is used." },
      {
        text: "OpenAI's terms say you may not share your credentials or make your account available to anyone else. Letting others use this login may break them.",
        link: { label: "Read OpenAI's terms", href: OPENAI_TERMS_URL },
      },
      { text: "The APAS server passes on the sign-in code. It never receives the login itself." },
      { text: `${who} can sign it out here. APAS signs it out if you lose access to ${hostname}.` },
    ],
    confirmLabel: "I understand, get a code",
  };
}

/** The two notes under a code. */
export const CODEX_CODE_NOTES = [
  "Only continue if you started this yourself.",
  "If ChatGPT says device codes are turned off, turn them on in ChatGPT's security settings, or ask your workspace's administrator, then get a new code.",
];

/** The code is shown either way: this browser's clock may be wrong, and the
 *  machine reports an expired sign-in by itself. */
export function codexCodeExpiryText(code: CodexDeviceCode, hostname: string, nowMs: number = Date.now()): string {
  const time = formatAutopilotTime(code.expiresAt, new Date(nowMs));
  const leave = `You can leave this page. The sign-in continues on ${hostname}.`;
  if (!time) return `The code works for a few minutes. ${leave}`;
  return Date.parse(code.expiresAt) <= nowMs
    ? `The code worked until ${time}. Get a new code if OpenAI does not accept it.`
    : `The code works until ${time}. ${leave}`;
}

/** What became of a request, in one line. */
export function codexRequestText(request: CodexInstanceRequest, hostname: string): string {
  const { action } = request;
  if (request.status === "refused") return request.reason ?? "The change was refused.";
  if (request.status === "unconfirmed") {
    return request.cause === "connection"
      ? `The connection closed before ${hostname} confirmed the change. It was not sent again. Check the list before trying again.`
      : `${hostname} did not confirm the change. Check the list before trying again.`;
  }
  const accepted = request.status === "accepted";
  switch (action.type) {
    case "add": return accepted ? `Added "${action.name}". It is signed out.` : "Adding…";
    case "rename": return accepted ? `Renamed to "${action.name}".` : "Renaming…";
    case "delete": return accepted ? `${hostname} is deleting it.` : "Deleting…";
    case "sign_in": return `Asking OpenAI for a code from ${hostname}. This can take a minute.`;
    case "cancel_sign_in": return accepted ? "The sign-in was cancelled." : "Cancelling the sign-in…";
    case "sign_out": return accepted ? `${hostname} is signing it out. Its tabs stop first.` : "Signing out…";
    default: return accepted ? "Done." : "Waiting…";
  }
}

// ---------------------------------------------------------------------------
// Choosing a login for a new tab
// ---------------------------------------------------------------------------

/** The Default login's key among the choices. An instance's key is its id. */
export const CODEX_DEFAULT_LOGIN = "default";

export interface CodexLoginChoice {
  key: string;
  /** What `addPane` takes; absent for Default. */
  codexInstance?: string;
  name: string;
  detail: string;
  /** How much of its limit is used, on a signed-in one that says so. */
  usage?: string;
  /** Whether a tab can run on it now. */
  usable: boolean;
  instance?: CodexInstance;
}

/**
 * Whether choosing Codex asks for a login first: the target machine is
 * online, supports named instances and has one. Otherwise choosing Codex
 * creates the tab on Default at once, as it always did.
 */
export function codexLoginStepNeeded(entry: CodexMachineEntry | undefined): entry is CodexMachineView {
  return entry?.accessible === true && entry.online && entry.supported && entry.instances.length > 0;
}

/** Whether the Codex entry offers **Add a login** itself: there is no login
 *  step yet to offer it in, and this person may add the first one. */
export function codexFirstLoginOffered(entry: CodexMachineEntry | undefined): entry is CodexMachineView {
  return entry?.accessible === true && entry.online && entry.supported && entry.canAdd
    && !entry.unavailableReason && entry.instances.length === 0;
}

export function codexLoginChoices(view: CodexMachineView, hostname: string, nowMs: number = Date.now()): CodexLoginChoice[] {
  return [
    {
      key: CODEX_DEFAULT_LOGIN,
      name: "Default",
      detail: codexDefaultLoginDetail(view, hostname),
      usable: true,
    },
    ...view.instances.map((instance): CodexLoginChoice => ({
      key: instance.instanceId,
      codexInstance: instance.instanceId,
      name: instance.name,
      detail: codexInstanceStateText(instance),
      usage: instance.state === "signed_in" ? codexUsageText(instance.limits, nowMs) : undefined,
      usable: instance.state === "signed_in",
      instance,
    })),
  ];
}

/** The login a new tab starts on unless the person picks another: the one last
 *  used on this machine in this browser, else the only one this person signed
 *  in, else Default. */
export function preselectedCodexLogin(view: CodexMachineView, lastUsed: string | null): string {
  const usable = view.instances.filter((instance) => instance.state === "signed_in");
  if (lastUsed === CODEX_DEFAULT_LOGIN || usable.some((instance) => instance.instanceId === lastUsed)) return lastUsed as string;
  const mine = usable.filter((instance) => instance.signedInByMe);
  return mine.length === 1 ? mine[0].instanceId : CODEX_DEFAULT_LOGIN;
}

function lastUsedKey(userId: string, machineId: string): string {
  return `apas_codex_instance:${userId}:${machineId}`;
}

export function lastUsedCodexLogin(userId: string | null, machineId: string): string | null {
  if (!userId || typeof localStorage === "undefined") return null;
  try {
    const stored = localStorage.getItem(lastUsedKey(userId, machineId));
    return stored === CODEX_DEFAULT_LOGIN || isCodexInstanceId(stored) ? stored : null;
  } catch {
    return null;
  }
}

/** Remember the login a tab was created on: its id and nothing else. */
export function rememberCodexLogin(userId: string | null, machineId: string, login: string): void {
  if (!userId || typeof localStorage === "undefined") return;
  if (login !== CODEX_DEFAULT_LOGIN && !isCodexInstanceId(login)) return;
  try {
    localStorage.setItem(lastUsedKey(userId, machineId), login);
  } catch {
    // Browser storage is unavailable: the next tab preselects without it.
  }
}
