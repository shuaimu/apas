import { describe, expect, it } from "vitest";
import type { SessionPaneSummary, UsageLimitsByProvider } from "@/lib/store";
import {
  activeUsageLimit,
  paneUsageLimit,
  parseUsageLimits,
  tabUsageLimits,
  usageLimitedLabel,
  usageLimitResetLabel,
} from "./usageLimitStatus";
import type { CodexInstance, CodexInstancesByMachine } from "./codexInstances";

const NOW = Date.parse("2026-08-20T20:00:00Z");

function claudePane(overrides: Partial<SessionPaneSummary> = {}): SessionPaneSummary {
  return {
    pane_id: 197,
    label: "Claude 4",
    kind: "terminal",
    provider: "claude",
    is_working: false,
    ...overrides,
  };
}

describe("usage limit availability", () => {
  it("returns the provider-confirmed limit while its reset is in the future", () => {
    const limits = {
      sevenDay: { utilization: 1 },
      usageLimited: {
        window: "weekly",
        resetsAt: "2026-08-23T13:00:00Z",
      },
    };

    expect(activeUsageLimit(limits, NOW)).toEqual(limits.usageLimited);
    expect(usageLimitedLabel(limits.usageLimited)).toBe("Weekly usage limited");
    expect(usageLimitResetLabel(limits.usageLimited, NOW)).toBe("Resets in 2d 17h");
  });

  it("does not infer blocking from a full meter without an explicit limit", () => {
    expect(activeUsageLimit({ sevenDay: { utilization: 1 } }, NOW)).toBeNull();
  });

  it("expires a stale blocking snapshot at the provider reset", () => {
    const limits = {
      usageLimited: {
        window: "weekly",
        resetsAt: "2026-08-20T19:59:59Z",
      },
    };
    expect(activeUsageLimit(limits, NOW)).toBeNull();
  });

  it("uses live CLI availability ahead of a stale pane-list snapshot", () => {
    const pane = claudePane({
      usage_limited: {
        window: "weekly",
        resets_at: "2026-08-23T13:00:00Z",
      },
    });
    const usage = new Map<string, UsageLimitsByProvider>([
      ["cli-1", { claude: { sevenDay: { utilization: 1 } } }],
    ]);

    expect(paneUsageLimit({ cliClientId: "cli-1" }, pane, usage, NOW)).toBeNull();
  });

  it("applies a Fable-scoped limit only to Fable panes", () => {
    const limited = {
      window: "weekly",
      resetsAt: "2026-08-23T13:00:00Z",
      model: "Fable",
    };
    const usage = new Map<string, UsageLimitsByProvider>([
      ["cli-1", { claude: { sevenDay: { utilization: 0.86 }, usageLimited: limited } }],
    ]);

    expect(paneUsageLimit(
      { cliClientId: "cli-1" },
      claudePane({ model: "claude-opus-4-6" }),
      usage,
      NOW,
    )).toBeNull();
    expect(paneUsageLimit(
      { cliClientId: "cli-1" },
      claudePane({ model: "claude-fable-5" }),
      usage,
      NOW,
    )).toEqual({ ...limited, allModelsUtilization: 0.86 });
    expect(usageLimitedLabel({ ...limited, allModelsUtilization: 0.86 }))
      .toBe("Fable weekly usage limited; all models at 86%");
  });

  it("keeps the scoped label concise when account utilization is unavailable", () => {
    expect(usageLimitedLabel({ window: "weekly", model: "Fable" }))
      .toBe("Fable weekly usage limited");
  });

  it("uses the pane snapshot when detailed account usage is private or absent", () => {
    const pane = claudePane({
      usage_limited: {
        window: "weekly",
        resets_at: "2026-08-23T13:00:00Z",
      },
    });

    expect(paneUsageLimit({}, pane, new Map(), NOW)).toEqual({
      window: "weekly",
      resetsAt: "2026-08-23T13:00:00Z",
    });
  });
});

describe("the limits of a tab on a named Codex instance", () => {
  const MACHINE = "machine-1";
  const INSTANCE = "0a1b2c3d4e5f";
  const LIMITED = { window: "weekly", resetsAt: "2026-08-23T13:00:00Z" };
  const defaultLimited = new Map<string, UsageLimitsByProvider>([["cli-1", { codex: { usageLimited: LIMITED } }]]);
  const defaultFree = new Map<string, UsageLimitsByProvider>([["cli-1", { codex: { sevenDay: { utilization: 0.1 } } }]]);

  function codexPane(overrides: Partial<SessionPaneSummary> = {}): SessionPaneSummary {
    return { pane_id: 4, label: "Codex 1", kind: "terminal", provider: "codex", is_working: false, machine_id: MACHINE, ...overrides };
  }

  function machines(limits: CodexInstance["limits"]): CodexInstancesByMachine {
    return {
      [MACHINE]: {
        accessible: true, online: true, supported: true, isOwner: false, canAdd: false, revision: 1,
        instances: [{
          instanceId: INSTANCE, name: "Team login", state: "signed_in", signedInByMe: false, runningTabs: 1, limits,
          canSignIn: false, canCancel: false, canSignOut: false, canRename: false, canDelete: false,
        }],
      },
    };
  }

  it("are the instance's, while a Default tab keeps the machine's own", () => {
    const named = codexPane({ codex_instance: INSTANCE });
    const session = { cliClientId: "cli-1" };
    expect(paneUsageLimit(session, named, defaultFree, NOW, machines({ usageLimited: LIMITED }))).toMatchObject({ window: "weekly" });
    expect(paneUsageLimit(session, codexPane(), defaultFree, NOW, machines({ usageLimited: LIMITED }))).toBeNull();
    // The other way round: Default has none left, the instance has.
    expect(paneUsageLimit(session, named, defaultLimited, NOW, machines({ sevenDay: { utilization: 0.2 } }))).toBeNull();
    expect(paneUsageLimit(session, codexPane(), defaultLimited, NOW, machines({ sevenDay: { utilization: 0.2 } }))).toMatchObject({ window: "weekly" });
  });

  it("come from the session list without a view of the machine, and never from Default", () => {
    const session = { cliClientId: "cli-1" };
    const limited = codexPane({
      codex_instance: INSTANCE,
      // The server fills this in from the instance's own report.
      usage_limited: { window: "weekly", resets_at: "2026-08-23T13:00:00Z" },
    });
    expect(paneUsageLimit(session, limited, defaultFree, NOW)).toMatchObject({ window: "weekly" });
    expect(paneUsageLimit(session, limited, defaultFree, NOW, { [MACHINE]: { accessible: false } })).toMatchObject({ window: "weekly" });
    // What the machine has reported since is newer.
    expect(paneUsageLimit(session, limited, defaultFree, NOW, machines({ sevenDay: { utilization: 0.2 } }))).toBeNull();

    const named = codexPane({ codex_instance: INSTANCE });
    expect(paneUsageLimit(session, named, defaultLimited, NOW)).toBeNull();
    expect(paneUsageLimit(session, named, defaultLimited, NOW, { [MACHINE]: { accessible: false } })).toBeNull();
    expect(paneUsageLimit(session, named, defaultLimited, NOW, { other: machines({ usageLimited: LIMITED })[MACHINE] })).toBeNull();
  });

  it("feed the usage meter of the open tab", () => {
    const client = { codex: { sevenDay: { utilization: 0.9 } }, claude: { sevenDay: { utilization: 0.3 } } };
    const held = machines({ sevenDay: { utilization: 0.2 } });
    const named = { codex_instance: INSTANCE, machine_id: MACHINE };
    expect(tabUsageLimits(named, "codex", client, held)?.sevenDay?.utilization).toBe(0.2);
    expect(tabUsageLimits(named, "codex", client, {})).toBeUndefined();
    expect(tabUsageLimits({ machine_id: MACHINE }, "codex", client, held)?.sevenDay?.utilization).toBe(0.9);
    expect(tabUsageLimits(named, "claude", client, held)?.sevenDay?.utilization).toBe(0.3);
    expect(tabUsageLimits(named, null, client, held)).toBeUndefined();
  });

  it("are read from the wire form, leaving out what is malformed", () => {
    expect(parseUsageLimits({
      five_hour: { utilization: 0.4, resets_at: "2026-08-23T13:00:00Z" },
      seven_day: { utilization: "0.4" },
      usage_limited: { window: " " },
      fetched_at: 7,
    })).toEqual({ fiveHour: { utilization: 0.4, resetsAt: "2026-08-23T13:00:00Z" } });
    expect(parseUsageLimits(null)).toEqual({});
  });
});
