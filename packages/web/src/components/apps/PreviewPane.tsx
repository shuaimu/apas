import { useEffect, useRef, useState } from "react";
import { Monitor, RefreshCw, Smartphone, ZoomIn } from "lucide-react";
import { appAction, message, type Host, type Preview } from "./api";

type Props = { visible: boolean; host: Host; id: string; preview: Preview; reload: () => void };

export function PreviewPane({ visible, host: { connection }, id, preview, reload }: Props) {
  const [width, setWidth] = useState<"fit" | "phone">("fit");
  const [expanded, setExpanded] = useState(false);
  const [state, setState] = useState("Test data");
  const [failed, setFailed] = useState("");
  const frame = useRef<HTMLIFrameElement>(null);
  useEffect(() => {
    const el = frame.current;
    if (!el) return;
    let revision = preview.dataRevision;
    let queue = Promise.resolve();
    let pending = 0;
    let active = true;
    let mounted = false;
    const channel = new MessageChannel();
    const close = () => {
      active = false;
      channel.port1.close();
      el.onload = null;
    };
    function fail(error: string) {
      if (!active) return;
      close();
      setFailed(error);
      setState("Unsaved");
    }
    setFailed("");
    setState(preview.readOnly ? "Read only" : "Test data");
    el.onload = () => {
      if (mounted) return fail("The app navigated away. Reload the preview.");
      mounted = true;
      // A sandboxed frame has an opaque origin. Send one port to that exact
      // window and accept only data saves, bound to this app and version.
      el.contentWindow?.postMessage({ type: "apas:mount", data: preview.data }, "*", [channel.port2]);
    };
    channel.port1.onmessage = ({ data }) => {
      if (!active || data?.type !== "save" || preview.readOnly) return;
      if (++pending > 16) return fail("Too many pending saves. Reload the preview.");
      setState("Saving…");
      queue = queue
        .then(async () => {
          if (!active) return;
          const value = data.data;
          if (
            !value ||
            typeof value !== "object" ||
            Array.isArray(value) ||
            new TextEncoder().encode(JSON.stringify(value)).length > 128 * 1024
          ) {
            throw new Error("App data must be a JSON object up to 128 KiB.");
          }
          const result = await appAction<{ dataRevision: number }>(
            { connection },
            {
              action: "save",
              id,
              version: preview.number,
              dataRevision: revision,
              data: value,
            },
          );
          revision = result.dataRevision;
          if (active && --pending === 0) setState("Saved");
        })
        .catch((error) => fail(message(error)));
    };
    el.srcdoc = preview.html;
    return close;
    // The host list refreshes independently. A fresh object for the same
    // connection must never remount a preview while the user is typing.
  }, [connection, id, preview]);

  useEffect(() => {
    if (!expanded) return;
    const escape = (e: KeyboardEvent) => {
      if (e.key === "Escape") setExpanded(false);
    };
    window.addEventListener("keydown", escape);
    return () => window.removeEventListener("keydown", escape);
  }, [expanded]);
  return (
    <div hidden={!visible} className={"a-preview" + (expanded ? " a-expanded" : "")}>
      <div className="a-preview-tools">
        <div className="a-actions">
          <button
            type="button"
            aria-label="Fit preview"
            title="Fit to window"
            aria-pressed={width === "fit"}
            onClick={() => setWidth("fit")}
          >
            <Monitor size={16} />
          </button>
          <button
            type="button"
            aria-label="Phone preview"
            title="Phone width"
            aria-pressed={width === "phone"}
            onClick={() => setWidth("phone")}
          >
            <Smartphone size={16} />
          </button>
        </div>
        <span role="status">{state}</span>
        <div className="a-actions">
          <button type="button" aria-label="Reload preview" title="Reload preview" onClick={reload}>
            <RefreshCw size={15} />
          </button>
          <button
            type="button"
            aria-label={expanded ? "Exit full preview" : "Expand preview"}
            aria-pressed={expanded}
            onClick={() => setExpanded(!expanded)}
          >
            <ZoomIn size={16} />
            {expanded && "Exit"}
          </button>
        </div>
      </div>
      {failed && (
        <p role="alert" className="a-error">
          {failed}
        </p>
      )}
      <iframe
        title="App preview"
        className={width === "phone" ? "a-phone" : undefined}
        ref={frame}
        sandbox="allow-scripts allow-forms"
        referrerPolicy="no-referrer"
        allow="camera 'none'; microphone 'none'; geolocation 'none'; clipboard-read 'none'; clipboard-write 'none'; payment 'none'"
      />
    </div>
  );
}
