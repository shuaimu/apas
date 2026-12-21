// The parent CLI owns the exclusive lock. Its only stdin message contains the
// authenticated bootstrap. Never include credentials in a URL or a response.
import { createHash } from "node:crypto";
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { WebSocket } from "ws";
import { Studio } from "./builder.mjs";
import { connections, savedConnections, editConnections, liveConnections } from "./providers.mjs";
import { Problem } from "./store.mjs";

process.umask(0o077);
const input = createInterface({ input: process.stdin });
let studio,
  socket,
  timer,
  stopping = false,
  owner;
const shutdown = async (code = 0) => {
  if (stopping) return;
  stopping = true;
  clearTimeout(timer);
  socket?.terminate();
  await studio?.close();
  process.exit(code);
};
input.on("close", () => shutdown());
process.on("SIGINT", () => shutdown());
process.on("SIGTERM", () => shutdown());

input.once("line", (line) => {
  try {
    const boot = JSON.parse(line);
    const configured = boot.edit ? null : connections(boot.connections);
    // Child processes such as the compiler do not need the host environment.
    for (const key of Object.keys(process.env)) {
      if (
        ![
          "PATH",
          "HOME",
          "USER",
          "LANG",
          "LC_ALL",
          "TMPDIR",
          "PLAYWRIGHT_BROWSERS_PATH",
          "XDG_CACHE_HOME",
          "XDG_RUNTIME_DIR",
          "LD_LIBRARY_PATH",
        ].includes(key)
      )
        delete process.env[key];
    }
    const url = new URL("/ws/apps", boot.server);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    url.search = new URLSearchParams({ name: boot.name, host: boot.host, protocol: "1" });
    let delay = 1000;
    function connect() {
      if (stopping) return;
      const ws = new WebSocket(url, {
        headers: { Authorization: "Bearer " + boot.token },
        handshakeTimeout: 15000,
        followRedirects: false,
        perMessageDeflate: false,
        maxPayload: 512 * 1024,
      });
      socket = ws;
      let ready = false;
      let expiry;
      function alive() {
        clearTimeout(expiry);
        expiry = setTimeout(() => ws.terminate(), 50000);
      }
      ws.on("open", alive);
      ws.on("ping", alive);
      // A ping after ready acknowledges admission to the host registry.
      ws.once("ping", () => {
        if (!ready) return;
        delay = 1000;
        console.log("Apps connected on " + boot.name + ". Open Apps in your APAS web UI (/code/apps).");
      });
      ws.on("unexpected-response", (_request, response) => {
        response.resume();
        const status = response.statusCode;
        if (status === 401 || status === 403 || status === 404 || status === 400) {
          console.error(
            status === 401 || status === 403
              ? "Apps login refused. Run apas login and restart the host."
              : "This server does not support this version of Apps.",
          );
          void shutdown(1);
        } else ws.terminate();
      });
      ws.on("error", () => ws.terminate());
      ws.on("message", async (bytes) => {
        try {
          const msg = JSON.parse(bytes.toString());
          if (!ready) {
            if (msg.protocol !== 1 || !/^[a-f0-9-]{36}$/.test(msg.owner) || (owner && owner !== msg.owner)) {
              throw new Problem("Unexpected app host identity.");
            }
            if (!studio) {
              owner = msg.owner;
              const scope = createHash("sha256").update([boot.server, owner, boot.host].join("/")).digest("hex");
              const home = join(boot.dir, scope);
              mkdirSync(home, { recursive: true, mode: 0o700 });
              if (boot.edit) {
                editConnections(home, boot.edit);
                console.log(
                  boot.edit.remove
                    ? "Removed the saved connection."
                    : "Saved the connection privately for this APAS account.",
                );
                void shutdown();
                return;
              }
              const read = liveConnections(() =>
                boot.connections ? configured : savedConnections(home, configured),
              );
              read();
              studio = new Studio(home, read);
            }
            ready = true;
            ws.send("ready");
            return;
          }
          const { id, command } = msg;
          if (typeof id !== "string" || !command || ws !== socket) return;
          let result;
          try {
            const value = await studio.handle(command);
            result = { ok: true, value };
          } catch (error) {
            result = {
              ok: false,
              error:
                error instanceof Problem ? error.message : "App host operation failed. Refresh before retrying.",
            };
          }
          let reply = JSON.stringify({ id, result });
          if (Buffer.byteLength(reply) > 4 * 1024 * 1024) {
            reply = JSON.stringify({
              id,
              result: { ok: false, error: "Response exceeds the Apps transfer limit." },
            });
          }
          if (ws.readyState === WebSocket.OPEN) ws.send(reply);
        } catch (error) {
          console.error(
            error instanceof Problem ? error.message : "Could not open app storage or process a server message.",
          );
          void shutdown(1);
        }
      });
      ws.on("close", () => {
        clearTimeout(expiry);
        if (stopping) return;
        if (boot.edit) {
          console.error("Connection edit failed. Check the server and login.");
          void shutdown(1);
          return;
        }
        studio?.interrupt();
        console.error("Apps disconnected. Reconnecting without replaying work.");
        timer = setTimeout(connect, delay);
        delay = Math.min(delay * 2, 30000);
      });
    }
    connect();
  } catch (error) {
    console.error(error instanceof Problem ? error.message : "Invalid Apps configuration.");
    void shutdown(1);
  }
});
