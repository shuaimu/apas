import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import type { AnchorHTMLAttributes } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useStore } from "@/lib/store";
import { Apps } from "./Apps";
import { appAction, type AppDetail, type Library, type Preview } from "./api";
import { BuilderForm } from "./BuilderForm";
import { Release } from "./Release";

const router = vi.hoisted(() => ({ push: vi.fn(), replace: vi.fn() }));
let search = "";
vi.mock("next/navigation", () => ({
  useRouter: () => router,
  useSearchParams: () => new URLSearchParams(search),
}));
vi.mock("next/link", () => ({
  default: (props: AnchorHTMLAttributes<HTMLAnchorElement>) => <a {...props} />,
}));

const initial = useStore.getInitialState();
const host = { host: "home", name: "Laptop", connection: "session-1" };
const library: Library = { apps: [], models: [], repositories: [], outputLimit: 12000 };
const app: AppDetail = {
  id: "notes",
  name: "Notes",
  current: 2,
  active: null,
  updated: "2026-12-10",
  revision: 6,
  brief: "Take notes",
  versions: [],
  runs: [],
  more: false,
  publications: [],
  deployment: null,
};
const button = (name: string) => screen.getByRole("button", { name });
const ok = (value: unknown) => Response.json({ ok: true, value });
const request = vi.fn<typeof fetch>();

beforeEach(() => {
  search = "";
  vi.stubGlobal("fetch", request);
  useStore.setState({ userId: "owner", token: "owner-token" });
});

afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
  useStore.setState(initial, true);
});

describe("Apps navigation", () => {
  it("sends signed-out owners to login with a return link and makes no requests", async () => {
    useStore.setState({ userId: null, token: null });
    render(<Apps />);
    await waitFor(() => expect(router.replace).toHaveBeenCalledWith(expect.stringMatching(/^\/login\?redirect=/)));
    expect(request).not.toHaveBeenCalled();
  });

  it("offers setup and a refresh when no machine is online", async () => {
    request.mockResolvedValueOnce(Response.json([]));
    render(<Apps />);
    await screen.findByText("Connect your machine");
    expect(document.body.textContent).toContain("apas apps setup");
    expect(request).toHaveBeenCalledOnce();
    expect(request.mock.calls[0][1]).toMatchObject({
      method: "GET",
      cache: "no-store",
      redirect: "error",
      headers: { Authorization: "Bearer owner-token" },
    });
  });

  it("never redirects a saved link to a different host with the same name", async () => {
    search = "host=missing&app=notes";
    request.mockResolvedValueOnce(Response.json([host]));
    render(<Apps />);
    await screen.findByText("App host offline");
    expect(request).toHaveBeenCalledOnce();
    expect(router.push).not.toHaveBeenCalled();
  });

  it("distinguishes machines with the same name before an owner chooses where to build", async () => {
    request.mockResolvedValueOnce(Response.json([host, { ...host, host: "office", connection: "session-2" }]));
    render(<Apps />);
    await screen.findByText("Choose an app host");
    for (const id of ["home", "office"]) {
      const choice = screen.getByRole("link", { name: "Laptop · " + id });
      expect(choice.getAttribute("href")).toBe("/code/apps?host=" + id);
    }
    expect(request).toHaveBeenCalledOnce();
  });

  it("can start the example without requesting model credentials", async () => {
    request.mockResolvedValueOnce(Response.json([host])).mockResolvedValueOnce(ok(library));
    request.mockImplementation(async (url, init) => {
      if (!init?.body) return Response.json([host]);
      const body = JSON.parse(String(init.body));
      return ok(body.action === "list" ? library : { id: body.id });
    });
    render(<Apps />);
    await screen.findByText("Use example");
    expect((button("Build app") as HTMLButtonElement).disabled).toBe(true);
    fireEvent.click(button("Use example"));
    await waitFor(() => expect(router.push).toHaveBeenCalledOnce());
    expect(request.mock.calls[2][0]).toMatch(/\/projects\/apps\/session-1$/);
    const command = JSON.parse(String(request.mock.calls[2][1]?.body));
    expect(command).toMatchObject({ action: "create", provider: "example" });
    expect(command.id).toBeTruthy();
    expect(router.push).toHaveBeenCalledWith("/code/apps?host=home&app=" + command.id);
    expect(document.querySelector('input[type="password"]')).toBeNull();
  });
});

describe("Owner actions", () => {
  it("discards a reply that settles after the account changes", async () => {
    let finish!: (response: Response) => void;
    request.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    const pending = appAction(host, { action: "get", id: app.id });
    act(() => useStore.setState({ userId: "other", token: "another-token" }));
    finish(ok(app));
    await expect(pending).rejects.toThrow("Account changed");
    expect(request).toHaveBeenCalledOnce();
  });

  it("does not replay a write after an unconfirmed response", async () => {
    request.mockRejectedValueOnce(new TypeError("offline"));
    await expect(appAction(host, { action: "deploy" })).rejects.toThrow("check the result");
    expect(request).toHaveBeenCalledOnce();
  });

  it("submits the chosen model, repair limit and only explicitly retired flows", () => {
    const submit = vi.fn();
    const preview = { source: { checks: [{ name: "Create" }, { name: "Vote" }] } } as Preview;
    render(
      <BuilderForm
        change
        preview={preview}
        busy={false}
        submit={submit}
        connections={vi.fn()}
        library={{ ...library, models: [{ id: "mine", model: "Model", api: "local", revision: "current" }] }}
      />,
    );
    fireEvent.change(screen.getByLabelText("Describe a change"), { target: { value: "Remove voting" } });
    fireEvent.change(screen.getByLabelText("Maximum model calls"), { target: { value: "1" } });
    fireEvent.click(screen.getByLabelText("Vote"));
    fireEvent.click(button("Build change"));
    expect(submit).toHaveBeenCalledWith(
      expect.objectContaining({
        provider: "mine",
        prompt: "Remove voting",
        retire: ["Vote"],
        attempts: 1,
      }),
    );
  });

  it("requires a fresh confirmation after the GitHub destination changes", async () => {
    request.mockResolvedValueOnce(ok({}));
    render(
      <Release
        host={host}
        app={app}
        busy={false}
        run={async (operation) => operation()}
        library={{ ...library, repositories: ["one/notes", "two/notes"] }}
      />,
    );
    fireEvent.click(button("Create draft PR"));
    fireEvent.change(screen.getByLabelText("Destination repository"), { target: { value: "two/notes" } });
    expect(screen.queryByText(/Publish v2/)).toBeNull();
    fireEvent.click(button("Create draft PR"));
    expect(request).not.toHaveBeenCalled();
    fireEvent.click(button("Publish v2 to two/notes"));
    await waitFor(() => expect(request).toHaveBeenCalledOnce());
    expect(JSON.parse(String(request.mock.calls[0][1]?.body))).toEqual({
      action: "publish",
      repository: "two/notes",
      id: "notes",
      revision: 6,
      version: 2,
      confirm: 2,
    });
  });

  it("invalidates draft approval on GitHub rotation without hiding the active local link", async () => {
    const link = "http://127.0.0.1:4050/#" + "a".repeat(43);
    request.mockResolvedValueOnce(ok({ url: link }));
    const release = (githubRevision: string) => (
      <Release
        host={host}
        app={{ ...app, deployment: { id: "running", version: 1 } }}
        busy={false}
        run={async (operation) => operation()}
        library={{ ...library, repositories: ["one/notes"], githubRevision }}
      />
    );
    const view = render(release("old"));
    expect(request).not.toHaveBeenCalled();
    fireEvent.click(button("Show private link"));
    await screen.findByDisplayValue(link);
    expect(JSON.parse(String(request.mock.calls[0][1]?.body))).toEqual({
      action: "deployment_link",
      id: "notes",
      release: "running",
      version: 1,
      confirm: 1,
    });
    fireEvent.click(button("Create draft PR"));
    expect(button("Publish v2 to one/notes")).toBeTruthy();
    view.rerender(release("new"));
    expect(screen.queryByText(/Publish v2/)).toBeNull();
    expect(screen.getByDisplayValue(link)).toBeTruthy();
    fireEvent.click(button("Hide link"));
    expect(screen.queryByDisplayValue(link)).toBeNull();
    expect(request).toHaveBeenCalledOnce();
  });
});

it("requires an explicit model selection again after a key rotation", () => {
  const submit = vi.fn();
  const form = (revision: string) => (
    <BuilderForm
      change
      busy={false}
      submit={submit}
      connections={vi.fn()}
      library={{ ...library, models: [{ id: "mine", model: "Model", api: "local", revision }] }}
    />
  );
  const view = render(form("first"));
  fireEvent.change(screen.getByLabelText("Describe a change"), { target: { value: "Add search" } });
  view.rerender(form("second"));
  expect((button("Build change") as HTMLButtonElement).disabled).toBe(true);
  fireEvent.change(screen.getByLabelText("Model"), { target: { value: "second" } });
  fireEvent.click(button("Build change"));
  expect(submit).toHaveBeenCalledWith(expect.objectContaining({ modelRevision: "second", prompt: "Add search" }));
});
