import { useState } from "react";
import { CheckCircle2, FileCode2, History, RotateCcw } from "lucide-react";
import { useAppQuery, type AppDetail, type Host, type Preview } from "./api";
import { RunEntry } from "./Activity";

export type SourceDraft = { version: number; tsx: string; css: string; runId?: string };

interface SourceProps {
  preview: Preview;
  draft: SourceDraft | null;
  setDraft: (draft: SourceDraft | null) => void;
  busy: boolean;
  save: (draft: SourceDraft) => void;
  progress?: string;
}

export function Source({ preview, draft, setDraft, busy, save, progress }: SourceProps) {
  const { source, number } = preview;
  const stale = draft && draft.version !== number;
  const files = {
    "App.tsx": draft?.tsx ?? source.tsx,
    "styles.css": draft?.css ?? source.css,
    "seed.json": JSON.stringify(source.seed, null, 2),
    "checks.json": JSON.stringify(source.checks, null, 2),
  };
  const [file, setFile] = useState<keyof typeof files>("App.tsx");
  const editable = !preview.readOnly && (file === "App.tsx" || file === "styles.css");
  const update = (value: string) => {
    const tsx = file === "App.tsx" ? value : files["App.tsx"];
    const css = file === "styles.css" ? value : files["styles.css"];
    setDraft(tsx === source.tsx && css === source.css ? null : { version: number, tsx, css });
  };
  return (
    <section className="a-source">
      <div className="a-row">
        <label className="a-select">
          <FileCode2 size={15} />
          <select
            aria-label="Source file"
            value={file}
            onChange={(e) => setFile(e.target.value as keyof typeof files)}
          >
            {Object.keys(files).map((name) => (
              <option key={name}>{name}</option>
            ))}
          </select>
        </label>
        <span>{draft ? "Draft from v" + draft.version : "Version " + number}</span>
      </div>
      {stale && (
        <p className="a-error" role="alert">
          The version changed on another screen. Copy your edits before discarding this draft.
        </p>
      )}
      {editable ? (
        <textarea
          key={file}
          aria-label={"Edit " + file}
          value={files[file]}
          spellCheck={false}
          autoCorrect="off"
          autoCapitalize="off"
          wrap="off"
          readOnly={!!stale || busy}
          onChange={(e) => update(e.target.value)}
        />
      ) : (
        <pre tabIndex={0}>{files[file]}</pre>
      )}
      {progress && <p role="status">{progress}</p>}
      {!preview.readOnly && (
        <div className="a-actions">
          <p>
            {draft
              ? "Edits stay in this tab until verified."
              : editable
                ? "Edit source here. Checks run without a model."
                : "Sample data and checks are read only."}
          </p>
          {draft && (
            <button className="a-button a-plain" disabled={busy} onClick={() => setDraft(null)}>
              Discard
            </button>
          )}
          {(editable || draft) && (
            <button
              className="a-button a-primary"
              disabled={busy || !draft || !!stale}
              onClick={() => draft && save(draft)}
            >
              Check and save
            </button>
          )}
        </div>
      )}
    </section>
  );
}

export function Checks({ preview }: { preview: Preview }) {
  return (
    <section className="a-inspect">
      <h2>Version {preview.number} checks</h2>
      <p>{preview.source.requirements}</p>
      <div className="a-proof">
        {preview.proof.map((p) => (
          <article key={p.label}>
            <h3>
              {p.label} · {p.width} × {p.height}
            </h3>
            {p.results.map((name) => (
              <p key={name}>
                <CheckCircle2 size={15} />
                {name}
              </p>
            ))}
            {p.image && (
              <img
                src={"data:image/jpeg;base64," + p.image}
                alt={p.label + " screenshot before checks"}
                width={p.width}
                height={p.height}
              />
            )}
          </article>
        ))}
      </div>
      <h3>Test steps</h3>
      {preview.source.checks.map((flow) => (
        <details key={flow.name}>
          <summary>{flow.name}</summary>
          <ol>
            {flow.steps.map((s, i) => (
              <li key={i}>
                {s.type} {s.label} {s.value && " · " + s.value}
              </li>
            ))}
          </ol>
        </details>
      ))}
    </section>
  );
}

type HistoryProps = {
  app: AppDetail;
  host: Host;
  busy: boolean;
  restore: (version: number) => void;
  inspect: (version: number) => void;
};
export function Versions({ app, host, restore, busy, inspect }: HistoryProps) {
  const [page, setPage] = useState(0);
  const [confirm, setConfirm] = useState<number | null>(null);
  const history = useAppQuery<AppDetail>(page ? { host, command: { action: "get", id: app.id, page } } : null);
  const data = page ? history.value : app;
  return (
    <section className="a-inspect">
      <h2>Versions</h2>
      <p>
        The current version runs in Preview. Restoring changes code only. Saved records and deployments stay in
        place.
      </p>
      {history.error && <p role="alert">{history.error}</p>}
      {data?.versions.map((v) => (
        <article className="a-version" key={v.number}>
          <div className="a-row">
            <h3>
              Version {v.number} {app.current === v.number && <span className="a-success"> · Current</span>}
            </h3>
            <time>{new Date(v.created).toLocaleString()}</time>
          </div>
          <p>{v.summary}</p>
          <div className="a-actions">
            <button className="a-button a-secondary" type="button" onClick={() => inspect(v.number)}>
              Inspect
            </button>
            {app.current !== v.number && confirm !== v.number && (
              <button
                disabled={busy || !!app.active}
                className="a-button a-plain"
                onClick={() => setConfirm(v.number)}
              >
                <RotateCcw size={14} />
                Restore
              </button>
            )}
            {confirm === v.number && (
              <>
                <button
                  className="a-button a-primary"
                  disabled={busy || !!app.active}
                  onClick={() => restore(v.number)}
                >
                  Restore version {v.number}
                </button>
                <button className="a-button a-plain" onClick={() => setConfirm(null)}>
                  Cancel
                </button>
              </>
            )}
          </div>
        </article>
      ))}
      {data && data.versions.length === 0 && <p>No verified versions on this page.</p>}
      <h3>
        <History size={17} />
        Build history
      </h3>
      {data?.runs.map((run) => (
        <RunEntry key={run.id} run={run} />
      ))}
      <div className="a-actions">
        {page > 0 && (
          <button className="a-button a-secondary" onClick={() => setPage(page - 1)}>
            Newer
          </button>
        )}
        {data?.more && (
          <button className="a-button a-secondary" onClick={() => setPage(page + 1)}>
            Earlier
          </button>
        )}
      </div>
    </section>
  );
}
