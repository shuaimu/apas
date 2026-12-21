import { useEffect, useRef, useState } from "react";
import {
  Activity as Pulse,
  ArrowLeft,
  ChevronRight,
  Code2,
  History,
  LoaderCircle,
  PanelTop,
  Play,
  RefreshCw,
  Rocket,
  ShieldCheck,
} from "lucide-react";
import Link from "next/link";
import {
  appAction,
  appHref,
  message,
  useAppQuery,
  type AppDetail,
  type Host,
  type Library,
  type Preview,
} from "./api";
import { BuilderForm } from "./BuilderForm";
import { Activity } from "./Activity";
import { PreviewPane } from "./PreviewPane";
import { Checks, Source, Versions, type SourceDraft } from "./Inspect";
import { Release } from "./Release";

const sections = [
  ["Build", Pulse],
  ["Preview", PanelTop],
  ["Code", Code2],
  ["Checks", ShieldCheck],
  ["Versions", History],
  ["Release", Rocket],
] as const;
type Section = (typeof sections)[number][0];
interface Props {
  host: Host;
  library: Library;
  id: string;
  refreshLibrary: () => void;
  connections: () => void;
}

export function Workspace({ host, library, id, refreshLibrary, connections }: Props) {
  const [section, select] = useState<Section>("Preview");
  const [inspected, inspect] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const doing = useRef(false);
  const [error, setError] = useState("");
  const [draft, setDraft] = useState<SourceDraft | null>(null);
  const [fast, setFast] = useState(true);
  const detail = useAppQuery<AppDetail>({ host, command: { action: "get", id } }, fast ? 1500 : 9000);
  const app = detail.value;
  const active = !!app?.active;
  const current = app?.current;
  const number = inspected ?? current;
  const historic = number !== current;
  const preview = useAppQuery<Preview>(
    number ? { host, current, command: { action: "preview", id, version: number } } : null,
  );
  const artifact = preview.value;
  const edit = draft?.runId ? app?.runs.find((run) => run.id === draft.runId) : undefined;
  const dirty = !!draft;
  useEffect(() => {
    if (!dirty) return;
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [dirty]);
  useEffect(() => {
    if (edit?.state === "ready") {
      setDraft(null);
      select((tab) => (tab === "Code" ? "Preview" : tab));
    }
  }, [edit?.state]);
  useEffect(() => {
    setFast(active);
  }, [active]);
  useEffect(() => {
    if (!current) return;
    refreshLibrary();
  }, [current, refreshLibrary]);

  async function run(operation: () => Promise<void>) {
    if (doing.current) return;
    doing.current = true;
    setError("");
    setBusy(true);
    try {
      await operation();
    } catch (e) {
      setError(message(e));
    } finally {
      doing.current = false;
      setBusy(false);
      detail.reload();
      refreshLibrary();
    }
  }
  if (detail.error)
    return (
      <div className="a-center">
        <p role="alert">{detail.error}</p>
        <button className="a-button a-secondary" onClick={detail.reload}>
          Refresh
        </button>
      </div>
    );
  if (!app)
    return (
      <p className="a-center" role="status">
        Opening workspace…
      </p>
    );
  const latest = app.runs[0];
  const showVersion = (version: number | null) => {
    inspect(version === current ? null : version);
    select("Preview");
  };
  const save = (source: SourceDraft) =>
    run(async () => {
      const runId = crypto.randomUUID();
      setDraft({ ...source, runId });
      await appAction(host, { ...source, action: "edit", id, revision: app.revision, runId });
    });
  const stop = () =>
    run(async () => {
      await appAction(host, { action: "stop", id, runId: app.active });
    });
  const restore = (version: number) =>
    run(async () => {
      await appAction(host, { action: "restore", id, revision: app.revision, version });
      showVersion(null);
    });
  return (
    <div className="a-workspace" data-view={section}>
      <div className="a-tools">
        <div className="a-app-name">
          <Link className="a-button a-plain" aria-label="All apps" href={appHref(host.host)}>
            <ArrowLeft size={17} />
          </Link>
          <h1>{app.name}</h1>
          {current && <span>v{current}</span>}
          <button
            type="button"
            className="a-button a-plain"
            aria-label="Refresh workspace"
            onClick={() => {
              detail.reload();
              preview.reload();
            }}
          >
            <RefreshCw size={15} />
          </button>
        </div>
        <nav aria-label="App tools" className="a-tabs">
          {sections.map(([name, Icon]) => (
            <button
              type="button"
              key={name}
              className={"a-tab a-" + name.toLowerCase() + "-tab"}
              aria-pressed={section === name}
              onClick={() => {
                if (name === "Release" || name === "Build") inspect(null);
                select(name);
              }}
            >
              <Icon size={16} />
              <span>{name}</span>
              {name === "Build" && active && <span className="a-dot" />}
              {name === "Code" && dirty && <span className="a-dot" title="Unsaved edits" aria-hidden="true" />}
            </button>
          ))}
        </nav>
      </div>
      {error && (
        <p className="a-error" role="alert">
          {error}{" "}
          <button type="button" onClick={() => setError("")}>
            Dismiss
          </button>
        </p>
      )}
      <div className="a-panels">
        <aside className="a-conversation" aria-label="Build">
          <Activity app={app} stop={stop} busy={busy} />
          {active ? (
            <div className="a-pending" role="status">
              <LoaderCircle className="a-spin" size={16} /> {latest?.events.at(-1)?.message || "Starting…"}
            </div>
          ) : historic ? (
            <button className="a-button a-secondary" onClick={() => showVersion(null)}>
              Return to current version
            </button>
          ) : dirty ? (
            <button type="button" className="a-button a-secondary" onClick={() => select("Code")}>
              Review unsaved code
            </button>
          ) : (
            <BuilderForm
              key={app.revision}
              library={library}
              change
              previous={app.runs.find((run) => run.provider !== "editor")?.provider}
              preview={artifact}
              busy={busy}
              connections={connections}
              initial={latest?.state !== "ready" && latest?.provider !== "editor" ? latest?.prompt : ""}
              submit={(request) =>
                run(async () => {
                  await appAction(host, {
                    ...request,
                    action: "change",
                    id,
                    revision: app.revision,
                    runId: crypto.randomUUID(),
                  });
                  select("Preview");
                })
              }
            />
          )}
        </aside>
        <section className="a-canvas" aria-label={section}>
          {historic && (
            <p className="a-banner">
              Inspecting version {number}. Changes are temporary.
              <button className="a-button a-plain" type="button" onClick={() => showVersion(null)}>
                Back to v{current}
                <ChevronRight size={14} />
              </button>
            </p>
          )}
          {artifact && (
            <PreviewPane
              key={"preview-" + artifact.number}
              visible={section === "Preview" || section === "Build"}
              id={id}
              host={host}
              preview={artifact}
              reload={preview.reload}
            />
          )}
          {section === "Versions" ? (
            <Versions app={app} host={host} busy={busy || dirty} restore={restore} inspect={showVersion} />
          ) : section === "Release" ? (
            <Release
              key={["release", app.revision, app.deployment?.id].join("-")}
              host={host}
              app={app}
              library={library}
              run={run}
              busy={busy}
            />
          ) : preview.error ? (
            <div className="a-center">
              <p role="alert">{preview.error}</p>
              <button type="button" className="a-button a-secondary" onClick={preview.reload}>
                Reload preview
              </button>
            </div>
          ) : !artifact ? (
            <div className="a-center">
              {active || current ? <LoaderCircle size={28} className="a-spin" /> : <Play size={24} />}
              <h2>
                {current ? "Opening preview" : active ? "Building your first version" : "No verified version yet"}
              </h2>
              {!current && <p role="status">{latest?.events.at(-1)?.message}</p>}
              <button type="button" className="a-button a-secondary a-touch" onClick={() => select("Build")}>
                View activity
              </button>
            </div>
          ) : section === "Code" ? (
            <Source
              preview={artifact}
              draft={historic ? null : draft}
              setDraft={setDraft}
              busy={busy || active}
              save={save}
              progress={edit?.events.at(edit.state === "failed" && edit.events.length > 1 ? -2 : -1)?.message}
            />
          ) : section === "Checks" ? (
            <Checks preview={artifact} />
          ) : null}
        </section>
      </div>
    </div>
  );
}
