import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { beforeEach, describe, expect, it } from "vitest";
import {
  codexAccountText,
  codexCodeExpiryText,
  codexDefaultLoginDetail,
  codexDeleteConfirmation,
  codexFirstLoginOffered,
  codexInstanceOfPane,
  codexInstanceStateText,
  codexLoginChoices,
  codexLoginStepNeeded,
  codexRequestText,
  codexSignInNotice,
  codexSignOutConfirmation,
  codexUsageText,
  CODEX_DEFAULT_LOGIN,
  CODEX_INSTANCE_NAME_MAX_CHARS,
  CODEX_INSTANCES_CAPABILITY,
  CODEX_SIGN_IN_NOTICE_VERSION,
  CODEX_VERIFICATION_URL_PREFIX,
  isCodexVerificationUrl,
  lastUsedCodexLogin,
  normalizeCodexInstanceName,
  parseCodexInstancesFrame,
  preselectedCodexLogin,
  rememberCodexLogin,
  type CodexInstance,
  type CodexInstanceRequest,
  type CodexMachineView,
} from "./codexInstances";

const MACHINE = "50000000-0000-4000-8000-000000000002";
const NOW = Date.parse("2026-12-28T18:00:00Z");
const RUST = readFileSync(resolve(__dirname, "../../../../crates/shared/src/codex_instances.rs"), "utf8");

type Raw = Record<string, unknown>;

function fixture(name: string): Raw {
  return JSON.parse(readFileSync(resolve(__dirname, "../../../protocol/fixtures", name), "utf8"));
}

/** The golden frame, with one change to its view or to one instance. */
function frame(change?: (view: Raw, instances: Raw[]) => void): Raw {
  const data = fixture("server-codex-instances.json");
  const view = data.view as Raw;
  change?.(view, view.instances as Raw[]);
  return data;
}

function view(change?: (view: Raw, instances: Raw[]) => void): CodexMachineView {
  const entry = parseCodexInstancesFrame(frame(change))?.entry;
  if (!entry?.accessible) throw new Error("the frame has no accessible view");
  return { ...entry, revision: 1 };
}

function instance(overrides: Partial<CodexInstance> = {}): CodexInstance {
  return { ...view().instances[0], ...overrides };
}

describe("the contract", () => {
  it("has the shared crate's constants", () => {
    const constant = (name: string) => RUST.match(new RegExp(`pub const ${name}: [^=]+= "?([^";]+)"?;`))?.[1];
    expect(CODEX_INSTANCES_CAPABILITY).toBe(constant("CODEX_INSTANCES_CAPABILITY"));
    expect(String(CODEX_INSTANCE_NAME_MAX_CHARS)).toBe(constant("CODEX_INSTANCE_NAME_MAX_CHARS"));
    expect(String(CODEX_SIGN_IN_NOTICE_VERSION)).toBe(constant("CODEX_SIGN_IN_NOTICE_VERSION"));
    expect(CODEX_VERIFICATION_URL_PREFIX).toBe(constant("CODEX_VERIFICATION_URL_PREFIX"));
  });

  it("refuses a name with the shared crate's rules and texts", () => {
    const rule = RUST.slice(RUST.indexOf("pub fn normalize_codex_instance_name"));
    const errorOf = (name: string) => normalizeCodexInstanceName(name).error ?? "accepted";
    const asRust = (text: string) => text
      .replace("40", "{CODEX_INSTANCE_NAME_MAX_CHARS}")
      .replaceAll("\"", "\\\"");
    for (const name of ["  ", "x".repeat(41), "a\u0007b", "a\u0085b", " dEfAuLt "]) {
      expect(errorOf(name)).not.toBe("accepted");
      expect(rule).toContain(`"${asRust(errorOf(name))}"`);
    }
    expect(errorOf("")).toBe("Give the Codex login a name.");
    expect(errorOf("x".repeat(41))).toBe("A Codex login's name is at most 40 characters.");
    expect(errorOf("a\u0007b")).toBe("A Codex login's name cannot contain control characters.");
    expect(errorOf("DEFAULT")).toBe("\"Default\" is the name of the machine's own Codex login. Choose another name.");
  });

  it("trims a name and counts characters, not code units or bytes", () => {
    expect(normalizeCodexInstanceName("\u0085  Team login \n")).toEqual({ name: "Team login" });
    expect(normalizeCodexInstanceName("\u{1F600}".repeat(40))).toEqual({ name: "\u{1F600}".repeat(40) });
    expect(normalizeCodexInstanceName("\u{1F600}".repeat(41)).error).toMatch(/at most 40/);
  });
});

describe("reading a view", () => {
  it("reads the golden frame", () => {
    const parsed = parseCodexInstancesFrame(frame());
    expect(parsed?.machineId).toBe(MACHINE);
    const golden = view();
    expect(golden).toMatchObject({ online: true, supported: true, isOwner: false, ownerEmail: "owner@example.com", canAdd: false });
    expect(golden.instances.map((entry) => [entry.name, entry.state])).toEqual([
      ["Team login", "signed_in"], ["Spare", "signed_out"], ["Mine", "signed_out"],
    ]);
    expect(golden.instances[0]).toMatchObject({
      signedInByEmail: "colleague@example.com",
      account: { email: "colleague@example.net", plan: "plus" },
      limits: { fiveHour: { utilization: 0.42, resetsAt: "2026-12-28T20:00:00Z" }, sevenDay: { utilization: 0.1 } },
      runningTabs: 2,
    });
    expect(golden.instances[2].signingIn?.code?.verificationUrl).toBe("https://auth.openai.com/codex/device");
  });

  it("keeps no access, no instances and a malformed frame apart", () => {
    expect(parseCodexInstancesFrame(fixture("server-codex-instances-inaccessible.json"))?.entry).toEqual({ accessible: false });
    expect(view((raw) => { raw.instances = []; }).instances).toEqual([]);
    expect(parseCodexInstancesFrame(frame((raw) => { delete raw.instances; }))).toBeNull();
    expect(parseCodexInstancesFrame(frame((raw) => { raw.accessible = "yes"; }))).toBeNull();
    expect(parseCodexInstancesFrame(frame((raw) => { delete raw.can_add; }))).toBeNull();
    expect(parseCodexInstancesFrame({ type: "codex_instances", machine_id: MACHINE })).toBeNull();
  });

  it("holds nothing of a machine whose access ended, whatever else the frame says", () => {
    const ended = parseCodexInstancesFrame(frame((raw) => { raw.accessible = false; }));
    expect(ended?.entry).toEqual({ accessible: false });
    const broken = parseCodexInstancesFrame(frame((raw) => { raw.accessible = false; delete raw.instances; }));
    expect(broken?.entry).toEqual({ accessible: false });
  });

  it("drops a malformed instance and keeps the others", () => {
    const malformed: [string, unknown][] = [
      ["instance_id", "../../etc/x"], ["instance_id", "0A1B2C3D4E5F"], ["name", " "], ["state", undefined],
      ["signed_in_by_me", "no"], ["running_tabs", -1], ["can_sign_out", undefined], ["can_delete", 1], ["signing_in", {}],
    ];
    for (const [field, value] of malformed) {
      const names = view((_, instances) => { instances[0][field] = value; }).instances.map((entry) => entry.name);
      expect(names, field).toEqual(["Spare", "Mine"]);
    }
  });

  it("leaves out a malformed label or limit alone", () => {
    const read = view((_, instances) => {
      instances[0].account = "colleague";
      instances[0].limits = { five_hour: { utilization: "much" }, seven_day: { utilization: 0.1 } };
      instances[0].signed_in_by_email = 7;
    }).instances[0];
    expect(read).toMatchObject({ name: "Team login", state: "signed_in", limits: { sevenDay: { utilization: 0.1 } } });
    expect(read.account).toBeUndefined();
    expect(read.signedInByEmail).toBeUndefined();
    expect(read.limits?.fiveHour).toBeUndefined();
  });

  it("reads a state it does not know as unknown, which cannot be used", () => {
    const newer = view((_, instances) => { instances[0].state = "expired"; });
    expect(newer.instances[0].state).toBe("unknown");
    expect(codexLoginChoices(newer, "zoo-005", NOW)[1].usable).toBe(false);
  });

  it("shows a code only to the person who asked for it", () => {
    const other = view((_, instances) => { (instances[2].signing_in as Raw).mine = false; }).instances[2];
    expect(other.signingIn).toEqual({ mine: false });
    expect(JSON.stringify(other)).not.toContain("WXYZ");
  });

  it("refuses a link that is not on OpenAI's sign-in host, and its code with it", () => {
    for (const link of [
      "https://auth.openai.com.evil.example/codex/device",
      "https://evil.example/https://auth.openai.com/",
      "https://auth.openai.com@evil.example/",
      "https://user:pw@auth.openai.com/codex/device",
      "http://auth.openai.com/codex/device",
      "https://auth.openai.com:8443/codex/device",
      "javascript:alert(1)//https://auth.openai.com/",
      "https://auth.openai.com",
      undefined,
    ]) {
      expect(isCodexVerificationUrl(link), String(link)).toBe(false);
      const refused = view((_, instances) => {
        ((instances[2].signing_in as Raw).code as Raw).verification_url = link;
      }).instances[2];
      expect(refused.signingIn).toEqual({ mine: true, codeRefused: true });
    }
    expect(isCodexVerificationUrl("https://auth.openai.com/codex/device")).toBe(true);
  });
});

describe("choosing a login", () => {
  const usable = (overrides: Partial<CodexMachineView> = {}): CodexMachineView => ({ ...view(), ...overrides });

  it("asks for a login only where the machine is online, knows instances and has one", () => {
    expect(codexLoginStepNeeded(usable())).toBe(true);
    expect(codexLoginStepNeeded(usable({ online: false }))).toBe(false);
    expect(codexLoginStepNeeded(usable({ supported: false }))).toBe(false);
    expect(codexLoginStepNeeded(usable({ instances: [] }))).toBe(false);
    expect(codexLoginStepNeeded({ accessible: false })).toBe(false);
    expect(codexLoginStepNeeded(undefined)).toBe(false);
  });

  it("offers the first login only to someone who may add one", () => {
    const empty = { instances: [], canAdd: true };
    expect(codexFirstLoginOffered(usable(empty))).toBe(true);
    expect(codexFirstLoginOffered(usable({ ...empty, canAdd: false }))).toBe(false);
    expect(codexFirstLoginOffered(usable({ ...empty, online: false }))).toBe(false);
    expect(codexFirstLoginOffered(usable({ ...empty, supported: false }))).toBe(false);
    expect(codexFirstLoginOffered(usable({ ...empty, unavailableReason: "No private local storage." }))).toBe(false);
    expect(codexFirstLoginOffered(usable({ canAdd: true }))).toBe(false);
    expect(codexFirstLoginOffered(undefined)).toBe(false);
  });

  it("lists Default first, then each instance with whose login it is and its use", () => {
    const choices = codexLoginChoices(view(), "zoo-005", NOW);
    expect(choices.map(({ key, codexInstance, name, detail, usage, usable: can }) => ({ key, codexInstance, name, detail, usage, can }))).toEqual([
      { key: "default", codexInstance: undefined, name: "Default", detail: "owner@example.com's login on zoo-005", usage: undefined, can: true },
      {
        key: "0a1b2c3d4e5f", codexInstance: "0a1b2c3d4e5f", name: "Team login", detail: "Signed in by colleague@example.com",
        usage: "42% of the 5-hour limit used, 10% of the weekly limit used", can: true,
      },
      { key: "1b2c3d4e5f6a", codexInstance: "1b2c3d4e5f6a", name: "Spare", detail: "Signed out", usage: undefined, can: false },
      { key: "2c3d4e5f6a7b", codexInstance: "2c3d4e5f6a7b", name: "Mine", detail: "You are signing in", usage: undefined, can: false },
    ]);
    expect(codexDefaultLoginDetail({ isOwner: true }, "zoo-005")).toBe("Your login on zoo-005");
    expect(codexDefaultLoginDetail({ isOwner: false }, "zoo-005")).toBe("The owner's login on zoo-005");
  });

  it("preselects the last used, else the only one this person signed in, else Default", () => {
    const team = "0a1b2c3d4e5f";
    const spare = "1b2c3d4e5f6a";
    expect(preselectedCodexLogin(view(), null)).toBe(CODEX_DEFAULT_LOGIN);
    expect(preselectedCodexLogin(view(), team)).toBe(team);
    // Signed out since, or gone.
    expect(preselectedCodexLogin(view(), spare)).toBe(CODEX_DEFAULT_LOGIN);
    expect(preselectedCodexLogin(view(), "ffffffffffff")).toBe(CODEX_DEFAULT_LOGIN);

    const mine = view((_, instances) => { instances[0].signed_in_by_me = true; });
    expect(preselectedCodexLogin(mine, null)).toBe(team);
    expect(preselectedCodexLogin(mine, CODEX_DEFAULT_LOGIN)).toBe(CODEX_DEFAULT_LOGIN);
    const two = view((_, instances) => {
      instances[0].signed_in_by_me = true;
      Object.assign(instances[1], { state: "signed_in", signed_in_by_me: true });
    });
    expect(preselectedCodexLogin(two, null)).toBe(CODEX_DEFAULT_LOGIN);
  });

  describe("what the browser remembers", () => {
    beforeEach(() => localStorage.clear());

    it("is an id for each person and machine, and nothing else", () => {
      rememberCodexLogin("user-1", MACHINE, "0a1b2c3d4e5f");
      rememberCodexLogin("user-1", "other-machine", CODEX_DEFAULT_LOGIN);
      expect({ ...localStorage }).toEqual({
        [`apas_codex_instance:user-1:${MACHINE}`]: "0a1b2c3d4e5f",
        "apas_codex_instance:user-1:other-machine": "default",
      });
      expect(lastUsedCodexLogin("user-1", MACHINE)).toBe("0a1b2c3d4e5f");
      expect(lastUsedCodexLogin("user-2", MACHINE)).toBeNull();
    });

    it("is never a name, and a stored one is not read", () => {
      rememberCodexLogin("user-1", MACHINE, "Team login");
      rememberCodexLogin(null, MACHINE, "0a1b2c3d4e5f");
      expect(localStorage.length).toBe(0);
      localStorage.setItem(`apas_codex_instance:user-1:${MACHINE}`, "Team login");
      expect(lastUsedCodexLogin("user-1", MACHINE)).toBeNull();
    });
  });
});

describe("a tab's instance", () => {
  it("is known only with a view of the tab's own machine", () => {
    const machines = { [MACHINE]: view() };
    expect(codexInstanceOfPane(machines, { codex_instance: "0a1b2c3d4e5f", machine_id: MACHINE })?.name).toBe("Team login");
    expect(codexInstanceOfPane(machines, { codex_instance: "0a1b2c3d4e5f", machine_id: "other" })).toBeUndefined();
    expect(codexInstanceOfPane(machines, { machine_id: MACHINE })).toBeUndefined();
    expect(codexInstanceOfPane({ [MACHINE]: { accessible: false } }, { codex_instance: "0a1b2c3d4e5f", machine_id: MACHINE })).toBeUndefined();
  });
});

describe("texts", () => {
  it("has the notice of design Decision 8 for someone who does not own the machine", () => {
    const notice = codexSignInNotice({ hostname: "zoo-005", instanceName: "Spare", isOwner: false, ownerEmail: "owner@example.com" });
    expect(notice).toEqual({
      version: 1,
      title: "Sign in to Codex on zoo-005",
      intro: "You will sign in to \"Spare\" with your own ChatGPT account. Read this first.",
      points: [
        { text: "Your login is stored in a file on zoo-005. owner@example.com owns that machine. owner@example.com, and any agent running there, can read and copy it." },
        { text: "Everyone who may run tabs on zoo-005 can use this login and spend your Codex quota. APAS does not ask you each time." },
        { text: "They also see your ChatGPT email and plan, your APAS email, and how much of your limit is used." },
        {
          text: "OpenAI's terms say you may not share your credentials or make your account available to anyone else. Letting others use this login may break them.",
          link: { label: "Read OpenAI's terms", href: "https://openai.com/policies/terms-of-use/" },
        },
        { text: "The APAS server passes on the sign-in code. It never receives the login itself." },
        { text: "You or owner@example.com can sign it out here. APAS signs it out if you lose access to zoo-005." },
      ],
      confirmLabel: "I understand, get a code",
    });
  });

  it("tells the machine's owner that they own it, and names nobody", () => {
    const notice = codexSignInNotice({ hostname: "zoo-005", instanceName: "Spare", isOwner: true, ownerEmail: "owner@example.com" });
    expect(notice.points[0].text).toContain("You own that machine.");
    expect(JSON.stringify(notice)).not.toContain("owner@example.com");
  });

  it("names the owner in words when the server did not say who it is", () => {
    const text = JSON.stringify(codexSignInNotice({ hostname: "zoo-005", instanceName: "Spare", isOwner: false }));
    expect(text).toContain("Someone else owns that machine.");
    expect(text).not.toContain("undefined");
  });

  it("says who is signed in, or signing in", () => {
    expect(codexInstanceStateText(instance({ signedInByMe: true }))).toBe("Signed in by you");
    expect(codexInstanceStateText(instance())).toBe("Signed in by colleague@example.com");
    expect(codexInstanceStateText(instance({ signedInByEmail: undefined }))).toBe("Signed in by an unknown person");
    expect(codexInstanceStateText(instance({ state: "signed_out" }))).toBe("Signed out");
    expect(codexInstanceStateText(instance({ state: "signed_out", signingIn: { mine: false } }))).toBe("Someone is signing in");
  });

  it("names the running tabs before a sign-out, and claims nothing about APAS's history before a delete", () => {
    expect(codexSignOutConfirmation(instance(), "zoo-005")).toEqual({
      title: "Sign out Team login?",
      body: ["2 tabs on zoo-005 stop. To be sure, also end the session in ChatGPT's security settings."],
      confirmLabel: "Sign out",
    });
    expect(codexSignOutConfirmation(instance({ runningTabs: 1 }), "zoo-005").body[0]).toMatch(/^1 tab on zoo-005 stops\./);
    expect(codexSignOutConfirmation(instance({ runningTabs: 0 }), "zoo-005").body[0]).toMatch(/^No tab on zoo-005/);

    const deletion = codexDeleteConfirmation(instance(), "zoo-005").body.join(" ");
    expect(deletion).toContain("2 tabs on zoo-005 stop.");
    expect(deletion).toContain("The history in APAS stays.");
    expect(deletion).toContain("end the session in ChatGPT's security settings");
    expect(codexDeleteConfirmation(instance({ state: "signed_out", runningTabs: 0 }), "zoo-005").body.join(" ")).not.toContain("ChatGPT");
  });

  it("shows a limit only while it is current", () => {
    expect(codexUsageText({ fiveHour: { utilization: 0.42, resetsAt: "2026-12-28T17:00:00Z" } }, NOW)).toBeUndefined();
    expect(codexUsageText({}, NOW)).toBeUndefined();
    expect(codexUsageText({ usageLimited: { window: "weekly", resetsAt: "2026-12-30T18:00:00Z" } }, NOW)).toBe("Weekly usage limited. Resets in 2d 0h.");
    expect(codexAccountText({ email: "me@example.com", plan: "plus" })).toBe("ChatGPT: me@example.com, Plus plan");
    expect(codexAccountText(undefined)).toBeUndefined();
  });

  it("says how long a code works, and never prints an invalid time", () => {
    const code = { verificationUrl: "https://auth.openai.com/codex/device", userCode: "WXYZ-12345", expiresAt: "2026-12-28T18:15:00Z" };
    expect(codexCodeExpiryText(code, "zoo-005", NOW)).toMatch(/^The code works until .+\. You can leave this page\. The sign-in continues on zoo-005\.$/);
    expect(codexCodeExpiryText(code, "zoo-005", Date.parse("2026-12-28T18:16:00Z"))).toMatch(/^The code worked until/);
    expect(codexCodeExpiryText({ ...code, expiresAt: "soon" }, "zoo-005", NOW)).not.toMatch(/Invalid|NaN/);
  });

  it("tells a refusal, a missing answer and a closed connection apart", () => {
    const request: CodexInstanceRequest = {
      requestId: "r", machineId: MACHINE, action: { type: "add", name: "Team login" }, status: "refused", reason: "That name is taken.", sentAt: 0,
    };
    expect(codexRequestText(request, "zoo-005")).toBe("That name is taken.");
    expect(codexRequestText({ ...request, status: "unconfirmed", cause: "timeout" }, "zoo-005"))
      .toBe("zoo-005 did not confirm the change. Check the list before trying again.");
    expect(codexRequestText({ ...request, status: "unconfirmed", cause: "connection" }, "zoo-005")).toMatch(/was not sent again/);
  });
});
