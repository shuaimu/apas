import { Check, CircleAlert, LoaderCircle, Square } from "lucide-react";
import { formatRelativeTime } from "@/lib/formatRelativeTime";
import type { AppDetail, Run } from "./api";

const status = {
  building: "Building",
  failed: "Build failed",
  ready: "Verified",
  stopped: "Stopped",
  interrupted: "Interrupted",
};
export function Activity({ app, stop, busy }: { app: AppDetail; stop: () => void; busy: boolean }) {
  const latest = app.runs[0];
  return (
    <div className="a-activity">
      <div className="a-row">
        <h2>Build activity</h2>
        {app.active && (
          <button className="a-button a-stop" disabled={busy} type="button" onClick={stop}>
            <Square size={11} fill="currentColor" />
            Stop
          </button>
        )}
      </div>
      {latest && <RunEntry run={latest} expanded />}
      {app.runs.slice(1).map((run) => (
        <RunEntry key={run.id} run={run} />
      ))}
    </div>
  );
}

export function RunEntry({ run, expanded = false }: { run: Run; expanded?: boolean }) {
  const working = run.state === "building";
  const passed = run.state === "ready";
  const usage = run.usage.reduce((n, entry) => n + (entry.input ?? 0) + (entry.output ?? 0), 0);
  const unknown = run.usage.some((entry) => entry.input === null || entry.output === null);
  return (
    <article className="a-run">
      <p className="a-request">{run.prompt}</p>
      <details open={expanded}>
        <summary>
          <span className={"a-result " + (passed ? "a-success" : working ? "a-working" : "a-warning")}>
            {working ? (
              <LoaderCircle size={14} className="a-spin" />
            ) : passed ? (
              <Check size={14} />
            ) : (
              <CircleAlert size={15} />
            )}
            {status[run.state]} {run.version && "v" + run.version}
          </span>
          <time dateTime={run.started} title={new Date(run.started).toLocaleString()}>
            {formatRelativeTime(new Date(run.started))}
          </time>
        </summary>
        <ol className="a-events">
          {run.events.map((event, i) => (
            <li key={i}>{event.message}</li>
          ))}
        </ol>
        {run.usage.length > 0 && (
          <p className="a-meta">
            {run.usage.length} {run.usage.length === 1 ? "call" : "calls"} ·{" "}
            {usage > 0 || !unknown ? usage.toLocaleString() + " tokens" : ""}
            {unknown ? (usage ? " (partial)" : "Usage unknown") : ""}
          </p>
        )}
      </details>
    </article>
  );
}
