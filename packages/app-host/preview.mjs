// Shared by the portable Node server and the clean browser verification page.
// This function has no closure dependencies. Its source is embedded in the
// trusted outer page, never in the untrusted component.
export function attach(frame, html, initial, write, problem) {
  const channel = new MessageChannel();
  let mounted = false;
  let pending = 0;
  let saves = Promise.resolve();
  let closed = false;
  function close() {
    closed = true;
    channel.port1.close();
    frame.onload = null;
  }
  function fail(message) {
    if (closed) return;
    close();
    problem(message);
  }
  frame.setAttribute("sandbox", "allow-scripts allow-forms");
  frame.setAttribute("referrerpolicy", "no-referrer");
  frame.onload = () => {
    if (mounted) {
      fail("The app navigated away. Reload the preview.");
      return;
    }
    mounted = true;
    frame.contentWindow.postMessage({ type: "apas:mount", data: initial }, "*", [channel.port2]);
  };
  channel.port1.onmessage = ({ data }) => {
    if (closed || data?.type !== "save") return;
    if (++pending > 16) return fail("Too many pending saves.");
    saves = saves
      .then(async () => {
        if (!closed) await write(data.data);
        pending--;
      })
      .catch((error) => fail(error.message));
  };
  frame.srcdoc = html;
  return close;
}
