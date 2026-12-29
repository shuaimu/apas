import { act, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "@/lib/store";
import { codexSignInNotice, CODEX_NO_ACCESS_TEXT, CODEX_SIGN_IN_NOTICE_VERSION } from "@/lib/codexInstances";
import { CodexSignInFlow } from "./CodexSignInFlow";
import {
  answerLast, connect, deliver, goOffline, HOST, MACHINE, MINE, sendNoAccess, sendView, sentChanges, setPhone, SID, SPARE, TEAM, type Raw,
} from "./codexTestHarness";

const CONFIRM = "I understand, get a code";
const NOTICE = codexSignInNotice({ hostname: HOST, instanceName: "Spare", isOwner: false, ownerEmail: "owner@example.com" });

const onClose = vi.fn();

function open(instanceId = SPARE) {
  return render(<CodexSignInFlow machineId={MACHINE} sessionId={SID} instanceId={instanceId} hostname={HOST} onClose={onClose} />);
}

const button = (name: string) => screen.queryByRole("button", { name });
const code = () => screen.queryByLabelText("Sign-in code");

function signingIn(instance: Raw, value: Raw) {
  Object.assign(instance, { signing_in: value, can_sign_in: false, can_cancel: true });
}

beforeEach(() => {
  connect();
  onClose.mockReset();
});

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  setPhone(false);
});

describe("CodexSignInFlow", () => {
  it("shows the whole notice first, and asks for a code only when it is confirmed", () => {
    sendView();
    open();
    const dialog = screen.getByRole("dialog", { name: `Sign in to Codex on ${HOST}` });
    expect(within(dialog).getByText(NOTICE.intro)).not.toBeNull();
    expect(within(dialog).getAllByRole("listitem").map((item) => item.textContent)).toEqual(
      NOTICE.points.map((point) => point.link ? `${point.text} ${point.link.label}` : point.text),
    );
    expect(within(dialog).getByRole("link", { name: "Read OpenAI's terms" }).getAttribute("rel")).toBe("noopener noreferrer");
    expect(code()).toBeNull();
    expect(sentChanges()).toEqual([]);

    fireEvent.click(button(CONFIRM)!);
    expect(sentChanges()).toMatchObject([{
      machine_id: MACHINE,
      session_id: SID,
      action: { type: "sign_in", instance_id: SPARE, notice: CODEX_SIGN_IN_NOTICE_VERSION },
    }]);
    expect(button(CONFIRM)).toBeNull();
    expect(screen.getByRole("status").textContent).toContain(`Asking OpenAI for a code from ${HOST}.`);
  });

  it("sends nothing when the notice is declined", () => {
    sendView();
    open();
    fireEvent.click(button("Cancel")!);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(sentChanges()).toEqual([]);
  });

  it("goes from the notice to the code and then to the result, as the machine reports them", () => {
    sendView();
    open();
    fireEvent.click(button(CONFIRM)!);
    answerLast();
    // Accepted, and not reported yet: the notice must not come back.
    expect(button(CONFIRM)).toBeNull();
    sendView((_, instances) => signingIn(instances[SPARE], { mine: true }));
    expect(screen.getByRole("status").textContent).toContain("Asking OpenAI for a code");
    expect(code()).toBeNull();

    sendView((_, instances) => signingIn(instances[SPARE], {
      mine: true,
      code: { verification_url: "https://auth.openai.com/codex/device", user_code: "ABCD-98765", expires_at: "2099-01-01T00:00:00Z" },
    }));
    expect(code()?.textContent).toContain("ABCD-98765");
    expect(screen.getByRole("link", { name: "Copy code and open page" }).getAttribute("href")).toBe("https://auth.openai.com/codex/device");
    expect(screen.getByRole("link", { name: "Copy code and open page" }).getAttribute("rel")).toBe("noopener noreferrer");
    expect(screen.getByText(/You can leave this page\. The sign-in continues on zoo-005\./)).not.toBeNull();
    expect(screen.getByText("Only continue if you started this yourself.")).not.toBeNull();
    expect(screen.getByText(/turn them on in ChatGPT's security settings/)).not.toBeNull();

    sendView((_, instances) => Object.assign(instances[SPARE], {
      state: "signed_in", signed_in_by_me: true, account: { email: "me@example.com", plan: "plus" }, can_sign_in: false, can_sign_out: true,
    }));
    expect(code()).toBeNull();
    expect(screen.getByRole("status").textContent).toContain(`You are signed in to "Spare" on ${HOST}.`);
    expect(screen.getByText("ChatGPT: me@example.com, Plus plan")).not.toBeNull();
    expect(sentChanges()).toHaveLength(1);
  });

  it("takes up a sign-in under way after a reload, without the notice or a new request", () => {
    sendView();
    open(MINE);
    expect(code()?.textContent).toContain("WXYZ-12345");
    expect(button(CONFIRM)).toBeNull();
    expect(sentChanges()).toEqual([]);
  });

  it("keeps the code through a lost connection, and shows it again on the next one", () => {
    sendView();
    open(MINE);
    goOffline();
    expect(code()?.textContent).toContain("WXYZ-12345");
    // What a new connection does first.
    act(() => useStore.setState({ connected: true, codexInstances: {} }));
    expect(code()).toBeNull();
    expect(screen.getByRole("status").textContent).toContain(`${HOST} has not reported its Codex logins yet.`);
    sendView();
    expect(code()?.textContent).toContain("WXYZ-12345");
  });

  it("shows another person's sign-in without a code or a link, whatever the frame holds", () => {
    sendView((_, instances) => {
      (instances[MINE].signing_in as Raw).mine = false;
      instances[MINE].can_cancel = false;
    });
    open(MINE);
    expect(screen.getByRole("status").textContent).toContain("Someone else is signing in to \"Mine\" now.");
    expect(document.body.textContent).not.toContain("WXYZ");
    expect(screen.queryByRole("link")).toBeNull();
    expect(button("Cancel sign-in")).toBeNull();
  });

  it("does not show a link that is not OpenAI's, nor its code", () => {
    sendView((_, instances) => {
      ((instances[MINE].signing_in as Raw).code as Raw).verification_url = "https://auth.openai.com.evil.example/codex/device";
    });
    open(MINE);
    expect(screen.getByRole("alert").textContent).toContain("is not a code for OpenAI's sign-in page");
    expect(screen.queryByRole("link")).toBeNull();
    expect(document.documentElement.innerHTML).not.toContain("evil.example");
    expect(document.body.textContent).not.toContain("WXYZ");
    expect(button("Cancel sign-in")).not.toBeNull();
  });

  it("copies the code before OpenAI's page opens, and says when it could not", async () => {
    sendView();
    open(MINE);
    const copied: string[] = [];
    const execCommand = vi.fn(() => {
      copied.push((document.activeElement as HTMLTextAreaElement).value);
      return true;
    });
    Object.defineProperty(document, "execCommand", { configurable: true, value: execCommand });
    const link = screen.getByRole("link", { name: "Copy code and open page" });
    link.addEventListener("click", (event) => event.preventDefault());
    await act(async () => { fireEvent.click(link); });
    expect(copied).toEqual(["WXYZ-12345"]);
    expect(screen.getByText("Copied.")).not.toBeNull();
    expect(document.querySelector("textarea")).toBeNull();

    execCommand.mockImplementation(() => false);
    await act(async () => { fireEvent.click(button("Copy code")!); });
    expect(screen.getByText(/The browser did not allow the copy\./)).not.toBeNull();
    Reflect.deleteProperty(document, "execCommand");
  });

  it("says when the code has run out", () => {
    vi.useFakeTimers({ now: Date.parse("2026-12-28T18:00:00Z") });
    sendView();
    open(MINE);
    expect(screen.getByText(/^The code works until/)).not.toBeNull();
    act(() => { vi.advanceTimersByTime(15 * 60_000 + 10); });
    expect(screen.getByText(/^The code worked until .* Get a new code/)).not.toBeNull();
  });

  it("closes once a cancel is accepted, and offers it only from the flag", () => {
    sendView();
    const { unmount } = open(MINE);
    fireEvent.click(button("Cancel sign-in")!);
    expect(sentChanges()).toMatchObject([{ action: { type: "cancel_sign_in", instance_id: MINE } }]);
    expect(onClose).not.toHaveBeenCalled();
    answerLast();
    expect(onClose).toHaveBeenCalledTimes(1);
    unmount();

    sendView((_, instances) => { instances[MINE].can_cancel = false; });
    open(MINE);
    expect(code()).not.toBeNull();
    expect(button("Cancel sign-in")).toBeNull();
  });

  it("gives the reason of a refusal or a failure, above the notice", () => {
    sendView();
    open();
    fireEvent.click(button(CONFIRM)!);
    answerLast({ accepted: false, reason: "Reload the page to read the current sign-in notice." });
    expect(screen.getByRole("alert").textContent).toContain("Reload the page to read the current sign-in notice.");
    expect(button(CONFIRM)).not.toBeNull();

    fireEvent.click(button(CONFIRM)!);
    answerLast();
    sendView((_, instances) => { instances[SPARE].failure = "Codex on zoo-005 is too old to sign in from APAS. Update Codex there."; });
    expect(screen.getByRole("alert").textContent).toContain("Update Codex there.");
    expect(screen.getByText(NOTICE.intro)).not.toBeNull();
  });

  it("says that nothing was sent while the page is offline", () => {
    sendView();
    open();
    goOffline();
    fireEvent.click(button(CONFIRM)!);
    expect(screen.getByRole("alert").textContent).toContain("Not connected to the server. Nothing was sent.");
    expect(sentChanges()).toEqual([]);
  });

  it("tells no view, no access, a deleted login and an offline machine apart", () => {
    open();
    expect(screen.getByRole("status").textContent).toContain(`${HOST} has not reported its Codex logins yet.`);
    sendNoAccess();
    expect(screen.getByRole("status").textContent).toContain(CODEX_NO_ACCESS_TEXT);
    expect(document.body.textContent).not.toContain("Spare");
    sendView((view) => { view.instances = []; });
    expect(screen.getByRole("status").textContent).toContain(`This Codex login is no longer on ${HOST}.`);
    sendView((view, instances) => { view.online = false; instances[SPARE].can_sign_in = false; });
    expect(screen.getByRole("status").textContent).toContain(`${HOST} is offline.`);
    expect(button(CONFIRM)).toBeNull();
  });

  it("offers no sign-in without the flag, also to the machine's owner", () => {
    sendView((view, instances) => { view.is_owner = true; instances[SPARE].can_sign_in = false; });
    open();
    expect(button(CONFIRM)).toBeNull();
    expect(screen.getByRole("status").textContent).toContain("You cannot sign in to \"Spare\" now.");
  });

  it("names the person of a login that someone else signed in to", () => {
    sendView();
    open(TEAM);
    expect(screen.getByRole("status").textContent).toContain("\"Team login\": Signed in by colleague@example.com.");
    expect(button(CONFIRM)).toBeNull();
  });

  it("ignores another page's receipt", () => {
    sendView();
    open();
    fireEvent.click(button(CONFIRM)!);
    deliver({ type: "codex_instance_receipt", machine_id: MACHINE, request_id: "another", accepted: false, reason: "No." });
    expect(screen.queryByRole("alert")).toBeNull();
  });
});
