"use client";

import { useEffect, useRef, useState } from "react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import {
  ArrowLeft,
  ArrowRight,
  Boxes,
  ChevronRight,
  Code2,
  Cpu,
  FileCode2,
  Github,
  Laptop,
  LayoutGrid,
  Monitor,
  Plug,
  Plus,
  RefreshCw,
  Server,
  X,
} from "lucide-react";
import { useStore } from "@/lib/store";
import { appAction, appHref, message, useAppQuery, type AppDetail, type Host, type Library } from "./api";
import { BuilderForm } from "./BuilderForm";
import { Workspace } from "./Workspace";

export function Apps() {
  const account = useStore((s) => s.userId);
  const token = useStore((s) => s.token);
  const [mounted, setMounted] = useState(false);
  const root = useRef<HTMLElement>(null);
  const router = useRouter();
  useEffect(() => {
    const viewport = window.visualViewport;
    const el = root.current;
    if (!viewport || !el) return;
    function update() {
      if (!viewport || !el) return;
      // Follow a mobile keyboard without undoing pinch zoom.
      const fit = Math.abs(viewport.scale - 1) < 0.01;
      el.style.setProperty("--apps-height", fit ? viewport.height + "px" : "100dvh");
      el.style.setProperty("--apps-top", fit ? viewport.offsetTop + "px" : "0px");
      el.toggleAttribute("data-keyboard", fit && viewport.height < window.innerHeight - 100);
    }
    update();
    viewport.addEventListener("resize", update);
    viewport.addEventListener("scroll", update);
    return () => {
      viewport.removeEventListener("resize", update);
      viewport.removeEventListener("scroll", update);
    };
  }, []);
  useEffect(() => {
    setMounted(true);
    if (!account || !token)
      router.replace("/login?redirect=" + encodeURIComponent(location.pathname + location.search));
  }, [account, token, router]);
  return (
    <main className="apps" ref={root}>
      {mounted && account && token ? (
        <Dashboard key={account} />
      ) : (
        <p role="status" className="a-center">
          Checking account…
        </p>
      )}
    </main>
  );
}

function Dashboard() {
  const query = useSearchParams();
  const router = useRouter();
  const hostId = query.get("host");
  const appId = query.get("app");
  const hosts = useAppQuery<Host[]>("hosts", 7500);
  const available = hosts.value ?? [];
  const hostLabel = (host: Host) =>
    available.some((other) => other.host !== host.host && other.name === host.name)
      ? host.name + " · " + host.host.slice(0, 8)
      : host.name;
  const selected = hostId
    ? available.find((h) => h.host === hostId)
    : available.length === 1 && !appId
      ? available[0]
      : undefined;
  const library = useAppQuery<Library>(selected ? { host: selected, command: { action: "list" } } : null, 12000);
  const [settings, showSettings] = useState(false);
  const refresh = () => {
    hosts.reload();
    library.reload();
  };
  const error = hosts.error ?? library.error;
  const inApp = Boolean(selected && appId && library.value);
  return (
    <div className={inApp ? "a-frame a-editor" : "a-frame"}>
      <header className="a-header">
        <nav aria-label="Apps navigation">
          <Link className="a-brand" href="/" title="Back to projects">
            <span>
              <Boxes size={19} />
            </span>
            <strong>APAS</strong>
          </Link>
          <ChevronRight size={14} />
          <Link className="a-breadcrumb" href={selected ? appHref(selected.host) : "/code/apps"}>
            Apps
          </Link>
          {appId && selected && (
            <>
              <ChevronRight size={14} />
              <span className="a-crumb-name">
                {library.value?.apps.find((a) => a.id === appId)?.name || "Workspace"}
              </span>
            </>
          )}
        </nav>
        <div className="a-actions">
          {available.length > 0 && !appId && (
            <label className="a-switch">
              <span className="a-dot" />
              <select
                aria-label="App host"
                value={selected?.host ?? ""}
                onChange={(e) => router.push(appHref(e.target.value))}
              >
                <option value="" disabled>
                  Choose host
                </option>
                {available.map((h) => (
                  <option key={h.connection} value={h.host}>
                    {hostLabel(h)}
                  </option>
                ))}
              </select>
            </label>
          )}
          {selected && appId && (
            <span className="a-machine-name">
              <span className="a-dot" />
              {hostLabel(selected)}
            </span>
          )}
          <button
            type="button"
            className="a-button a-plain"
            aria-label="Connections"
            onClick={() => showSettings(true)}
          >
            <Plug size={16} />
            <span className="a-wide">Connections</span>
          </button>
          <Link href="/" className="a-button a-secondary a-wide">
            <Code2 size={16} />
            Projects
          </Link>
        </div>
      </header>
      {error ? (
        <div className="a-center">
          <p role="alert">{error}</p>
          <button className="a-button a-secondary" onClick={refresh}>
            Refresh
          </button>
        </div>
      ) : !hosts.value ? (
        <p className="a-center" role="status">
          Looking for your app host…
        </p>
      ) : !selected ? (
        <div className="a-library">
          {hostId || appId ? (
            <section className="a-center">
              <Server size={32} />
              <h1>App host offline</h1>
              <p>Start Apps on the original machine to reopen this workspace.</p>
              <Link href="/code/apps" className="a-button a-secondary">
                <ArrowLeft size={16} /> All hosts
              </Link>
            </section>
          ) : available.length ? (
            <section className="a-center">
              <h1>Choose an app host</h1>
              {available.map((h) => (
                <Link key={h.connection} className="a-button a-secondary" href={appHref(h.host)}>
                  <Laptop size={16} />
                  {hostLabel(h)}
                  <ArrowRight size={16} />
                </Link>
              ))}
            </section>
          ) : (
            <Setup refresh={refresh} />
          )}
        </div>
      ) : !library.value ? (
        <p role="status" className="a-center">
          Opening apps on {selected.name}…
        </p>
      ) : appId ? (
        <Workspace
          key={selected.connection + appId}
          host={selected}
          library={library.value}
          id={appId}
          refreshLibrary={library.reload}
          connections={() => showSettings(true)}
        />
      ) : (
        <Home
          key={selected.connection}
          host={selected}
          library={library.value}
          refresh={refresh}
          connections={() => showSettings(true)}
        />
      )}
      {settings && (
        <Connections close={() => showSettings(false)} host={selected} library={library.value} refresh={refresh} />
      )}
    </div>
  );
}

function Home({
  host,
  library,
  refresh,
  connections,
}: {
  host: Host;
  library: Library;
  refresh: () => void;
  connections: () => void;
}) {
  const router = useRouter();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const submitting = useRef(false);
  const create = async (request: object) => {
    if (submitting.current) return;
    submitting.current = true;
    setBusy(true);
    setError("");
    try {
      const id = crypto.randomUUID();
      const created = await appAction<AppDetail>(host, {
        action: "create",
        id,
        runId: crypto.randomUUID(),
        ...request,
      });
      if (created.id !== id) throw new Error("Could not confirm this app. Refresh your apps.");
      refresh();
      router.push(appHref(host.host, id));
    } catch (error) {
      setError(message(error));
      submitting.current = false;
      setBusy(false);
      refresh();
    }
  };
  return (
    <div className="a-library">
      <section className="a-intro">
        <div className="a-kicker">
          <LayoutGrid size={16} /> NEW APP
        </div>
        <h1>What would you like to build?</h1>
        <p>Describe a web app. Review it on your machine, then refine it one change at a time.</p>
      </section>
      {error && (
        <p role="alert" className="a-error">
          {error}
        </p>
      )}
      <BuilderForm library={library} busy={busy} submit={create} connections={connections} />
      <section className="a-starter">
        <span className="a-example-icon">
          <FileCode2 size={20} />
        </span>
        <div>
          <h2>Try a feedback board</h2>
          <p>Voting, status filters and saved requests. No model call.</p>
        </div>
        <button
          type="button"
          disabled={busy}
          className="a-button a-secondary"
          onClick={() => create({ name: "Feedback board", provider: "example" })}
        >
          Use example <ArrowRight size={15} />
        </button>
      </section>
      <section aria-labelledby="your-apps" className="a-collection">
        <div className="a-row">
          <h2 id="your-apps">Your apps</h2>
          <button type="button" aria-label="Refresh apps" className="a-button a-plain" onClick={refresh}>
            <RefreshCw size={15} />
          </button>
        </div>
        {library.apps.length ? (
          <div className="a-grid">
            {library.apps.map((app) => (
              <Link className="a-tile" key={app.id} href={appHref(host.host, app.id)}>
                <span className="a-tile-icon">
                  <Monitor size={20} />
                </span>
                <div>
                  <h3>{app.name}</h3>
                  <p>
                    {app.active ? "Building…" : app.current ? "Version " + app.current : "Needs review"} ·{" "}
                    {new Date(app.updated).toLocaleDateString()}
                  </p>
                </div>
                <ChevronRight size={16} />
              </Link>
            ))}
          </div>
        ) : (
          <p className="a-empty">Your first app on {host.name} will appear here.</p>
        )}
      </section>
    </div>
  );
}

function Setup({ refresh }: { refresh: () => void }) {
  return (
    <section className="a-setup">
      <div className="a-kicker">
        <Laptop size={17} /> APPS
      </div>
      <h1>Connect your machine</h1>
      <p>Build and test web apps on hardware you control. Your machine keeps the source, versions and app data.</p>
      <div className="a-panel">
        <h2>Start an app host</h2>
        <p>
          On a computer with the current APAS CLI, Node.js 24+ and npm, sign in to the same APAS server you use
          here.
        </p>
        <pre>
          apas login{"\n"}apas apps setup{"\n"}apas apps
        </pre>
        <p>
          Setup installs pinned dependencies and Chromium. Leave the final command running. You can try the example
          without an AI account.
        </p>
        <button className="a-button a-primary" type="button" onClick={refresh}>
          <RefreshCw size={16} />
          Check for hosts
        </button>
      </div>
      <Link href="/" className="a-button a-plain">
        <ArrowLeft size={15} />
        Back to projects
      </Link>
    </section>
  );
}

function Connections({
  host,
  library,
  close,
  refresh,
}: {
  host?: Host;
  library?: Library;
  close: () => void;
  refresh: () => void;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const el = dialog.current;
    el?.showModal();
    return () => el?.close();
  }, []);
  return (
    <dialog className="a-dialog" ref={dialog} onCancel={close} aria-labelledby="connections-title">
      <div className="a-row">
        <h2 id="connections-title">Connections</h2>
        <button type="button" className="a-button a-plain" onClick={close} aria-label="Close connections">
          <X size={18} />
        </button>
      </div>
      <div className="a-row">
        <h3>
          <Laptop size={17} />
          App host
        </h3>
        <button type="button" className="a-button a-plain" onClick={refresh}>
          <RefreshCw size={14} />
          Refresh
        </button>
      </div>
      <p>{host ? host.name : "No host selected"}</p>
      <h3>
        <Cpu size={17} />
        Models
      </h3>
      {library?.models.length ? (
        library.models.map((model) => (
          <p key={model.id}>
            {model.model} · {model.api} ({model.id})
          </p>
        ))
      ) : (
        <p>No models configured. The example still works.</p>
      )}
      <h3>
        <Github size={17} />
        GitHub
      </h3>
      <p>{library?.repositories.join(", ") || "No repositories configured."}</p>
      <h3>
        <Plus size={17} />
        Add or change connections
      </h3>
      <p>
        Open another terminal on the host. Run the commands you need, replacing MODEL and OWNER/REPO. Leave the
        host running.
      </p>
      <pre>
        apas apps connect openai --model MODEL{"\n"}apas apps connect anthropic --model MODEL{"\n"}apas apps
        connect local --model MODEL{"\n"}apas apps connect github --repo OWNER/REPO
      </pre>
      <p>
        Enter API keys and tokens at the hidden prompt. Never paste them into an app brief. These commands save
        connections locally for your APAS account.
      </p>
      <p>
        Local uses <code>127.0.0.1:11434/v1/chat/completions</code> by default. For GitHub, choose a token with
        Contents and Pull requests write access for the selected repositories.
      </p>
      <p>
        Use <code>apas apps disconnect NAME</code> to remove a saved connection. Refresh here to see the changes.
        Hosts started with <code>--connections</code> use only that file.
      </p>
    </dialog>
  );
}
