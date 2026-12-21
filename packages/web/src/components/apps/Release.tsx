import { useState } from "react";
import { ArrowUpRight, Copy, Download, Github, Server } from "lucide-react";
import { appAction, type AppDetail, type Host, type Library } from "./api";

interface Props {
  host: Host;
  app: AppDetail;
  library: Library;
  busy: boolean;
  run: (operation: () => Promise<void>) => Promise<void>;
}

export function Release({ host, app, library, busy, run }: Props) {
  const [confirm, setConfirm] = useState<"deploy" | "undeploy" | null>(null);
  const [copied, setCopied] = useState(false);
  const [privateLink, setPrivateLink] = useState("");
  const deployed = app.deployment;
  const blocked = busy || !!app.active;
  const current = app.current;
  if (!current) return <p className="a-center">A verified version is required for release.</p>;
  const version = { id: app.id, revision: app.revision, version: current, confirm: current };
  const reveal = () =>
    run(async () => {
      if (!deployed) return;
      const { url } = await appAction<{ url: string }>(host, {
        action: "deployment_link",
        id: app.id,
        version: deployed.version,
        confirm: deployed.version,
        release: deployed.id,
      });
      if (!/^http:\/\/127\.0\.0\.1:\d{1,5}\/#[-\w]{43}$/.test(url))
        throw new Error("Invalid local deployment link.");
      setPrivateLink(url);
      setCopied(false);
    });
  const download = () =>
    run(async () => {
      const { zip } = await appAction<{ zip: string }>(host, { ...version, action: "export" });
      const data = Uint8Array.from(atob(zip), (ch) => ch.charCodeAt(0));
      const link = document.createElement("a");
      link.href = URL.createObjectURL(new Blob([data], { type: "application/zip" }));
      link.download = "apas-app-" + app.id.slice(0, 8) + "-v" + current + ".zip";
      link.click();
      setTimeout(() => URL.revokeObjectURL(link.href), 5000);
    });
  const act = (action: "deploy" | "undeploy") =>
    run(async () => {
      await appAction(
        host,
        action === "undeploy"
          ? {
              action,
              id: app.id,
              version: deployed?.version,
              confirm: deployed?.version,
              release: deployed?.id,
            }
          : { ...version, action },
      );
      setConfirm(null);
    });
  return (
    <section className="a-inspect">
      <h2>Release version {current}</h2>
      <p>
        Review the source and browser checks first. Downloads and GitHub drafts exclude test records and connection
        keys.
      </p>
      <article className="a-version">
        <h3>
          <Download size={17} />
          Download source
        </h3>
        <p>
          Includes React source, the verified build and a Node.js 24 server with SQLite. Unzip and run{" "}
          <code>node server.mjs</code>.
        </p>
        <button className="a-button a-secondary" disabled={busy} onClick={download}>
          Download ZIP
        </button>
      </article>
      <article className="a-version">
        <h3>
          <Server size={17} />
          Deploy on {host.name}
        </h3>
        {deployed ? (
          <>
            <p>
              Version {deployed.version} is running on this host. Anyone on that machine with the private link can
              read and edit the app data.
            </p>
            {privateLink ? (
              <div className="a-actions">
                <input
                  type="text"
                  className="a-release-link"
                  aria-label="Private deployment link"
                  value={privateLink}
                  readOnly
                  onFocus={(e) => e.target.select()}
                />
                <button
                  className="a-button a-secondary"
                  onClick={async () => {
                    try {
                      await navigator.clipboard.writeText(privateLink);
                      setCopied(true);
                    } catch {
                      setCopied(false);
                      document.querySelector<HTMLInputElement>(".a-release-link")?.select();
                    }
                  }}
                >
                  <Copy size={15} />
                  {copied ? "Copied" : "Copy private link"}
                </button>
                <button className="a-button a-plain" onClick={() => setPrivateLink("")}>
                  Hide link
                </button>
              </div>
            ) : (
              <button disabled={busy} className="a-button a-secondary" onClick={reveal}>
                Show private link
              </button>
            )}
          </>
        ) : (
          <p>
            Starts a private service on loopback with its own saved records. Only browsers on {host.name} can use
            its link. Stopping the host also stops this deployment.
          </p>
        )}
        {confirm === (deployed ? "undeploy" : "deploy") ? (
          <div className="a-actions">
            <button
              className="a-button a-primary"
              disabled={deployed ? busy : blocked}
              onClick={() => act(deployed ? "undeploy" : "deploy")}
            >
              {deployed ? "Confirm stop" : "Start version " + current + " on " + host.name}
            </button>
            <button className="a-button a-plain" onClick={() => setConfirm(null)}>
              Cancel
            </button>
          </div>
        ) : (
          <button
            className="a-button a-secondary"
            disabled={deployed ? busy : blocked}
            onClick={() => setConfirm(deployed ? "undeploy" : "deploy")}
          >
            {deployed ? "Stop deployment" : "Deploy locally"}
          </button>
        )}
      </article>
      <GitHubRelease
        key={library.githubRevision}
        host={host}
        app={app}
        library={library}
        run={run}
        busy={busy}
        current={current}
      />
    </section>
  );
}

// Rotating the GitHub connection invalidates only the destination and its
// confirmation. It must not take a local deployment link off the screen.
function GitHubRelease({ host, app, library, busy, run, current }: Props & { current: number }) {
  const [repository, setRepository] = useState(library.repositories[0] ?? "");
  const [confirm, setConfirm] = useState(false);
  const blocked = busy || !!app.active;
  const publish = app.publications.find((p) => p.repository === repository && p.version === current);
  const publishDraft = () =>
    run(async () => {
      await appAction(host, {
        action: "publish",
        id: app.id,
        revision: app.revision,
        version: current,
        confirm: current,
        repository,
        githubRevision: library.githubRevision,
      });
      setConfirm(false);
    });
  return (
    <article className="a-version">
      <h3>
        <Github size={17} />
        GitHub
      </h3>
      {library.repositories.length ? (
        <>
          <p>
            Create a branch and draft PR. Files go under <code>apps/{app.id}/</code> in the selected repository.
          </p>
          <label className="a-select">
            <select
              aria-label="Destination repository"
              value={repository}
              disabled={busy}
              onChange={(e) => {
                setRepository(e.target.value);
                setConfirm(false);
              }}
            >
              {library.repositories.map((repo) => (
                <option key={repo}>{repo}</option>
              ))}
            </select>
          </label>
          {!publish &&
            (confirm ? (
              <>
                <p>
                  This shares app source and sample data with the repository’s readers. Publishing can trigger
                  repository CI.
                </p>
                <div className="a-actions">
                  <button className="a-button a-primary" disabled={blocked} onClick={publishDraft}>
                    Publish v{current} to {repository}
                  </button>
                  <button className="a-button a-plain" onClick={() => setConfirm(false)}>
                    Cancel
                  </button>
                </div>
              </>
            ) : (
              <button className="a-button a-secondary" disabled={blocked} onClick={() => setConfirm(true)}>
                Create draft PR
              </button>
            ))}
        </>
      ) : (
        <p>Connect a GitHub repository on this app host to publish a draft PR.</p>
      )}
      {app.publications.map((p) => (
        <div className="a-publication" key={p.branch + p.repository}>
          <p>
            v{p.version} · {p.repository} · {p.state}
          </p>
          <code>{p.branch}</code>
          {p.url && /^https:\/\/github\.com\/[\w-]+\/[\w.-]+\/pull\/\d+$/.test(p.url) && (
            <a href={p.url} target="_blank" rel="noreferrer" className="a-button a-secondary">
              View PR <ArrowUpRight size={15} />
            </a>
          )}
          {p.state === "uncertain" && (
            <button
              className="a-button a-secondary"
              disabled={busy}
              onClick={() =>
                run(async () => {
                  await appAction(host, {
                    id: app.id,
                    action: "publish",
                    repository: p.repository,
                    version: p.version,
                    confirm: p.version,
                    reconcile: true,
                    githubRevision: library.githubRevision,
                  });
                })
              }
            >
              Check GitHub
            </button>
          )}
        </div>
      ))}
    </article>
  );
}
