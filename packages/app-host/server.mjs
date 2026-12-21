// Portable runtime. Requires only Node 24+ and preview.mjs. No APAS account,
// model credentials, build dependencies, or third-party hosting are needed.
import { randomBytes } from "node:crypto";
import { readFileSync } from "node:fs";
import { createServer } from "node:http";
import { resolve } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { fileURLToPath } from "node:url";
import { attach } from "./preview.mjs";

// Only this fixed page handles the deployment secret. URL fragments never
// reach the HTTP server. Cookies would be shared by other loopback ports.
const page = `<!doctype html><html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Web app</title>
<style>html,body,iframe{height:100%;width:100%;margin:0;border:0;display:block}body{font:16px system-ui}p{padding:1rem}p:empty{display:none}</style>
</head><body><p role="alert"></p><iframe title="Application" sandbox="allow-scripts allow-forms" referrerpolicy="no-referrer"></iframe>
<script type="module">
${attach.toString()}
const key = location.hash.slice(1) || sessionStorage.getItem("session");
history.replaceState(null,"","/");
function fail(message) {
  document.querySelector("p").textContent = message;
  document.querySelector("iframe").remove();
}
async function request(method,body) {
  const response = await fetch("/app",{
    method, headers:{Authorization:"Bearer " + key,"Content-Type":"application/json"},
    body:JSON.stringify(body),cache:"no-store",redirect:"error",credentials:"omit"
  });
  if (!response.ok) throw new Error(response.status===409 ? "Data changed in another tab. Reload to continue." :
    response.status===401 ? "Use the private link from the app owner." : "Could not load or save this app.");
  return response.json();
}
try {
  const app = await request("GET");
  sessionStorage.setItem("session",key);
  let revision = app.revision;
  attach(document.querySelector("iframe"),app.html,app.data,async data => {
    const saved = await request("PUT",{revision,data});
    revision = saved.revision;
  },fail);
} catch (error) {fail(error.message)}
</script></body></html>`;

const limit = 128 * 1024;
export async function serve({ html, seed, path, port = 0 }) {
  const key = randomBytes(32).toString("base64url");
  const db = new DatabaseSync(path);
  db.exec(
    "CREATE TABLE IF NOT EXISTS document (id INTEGER PRIMARY KEY, data TEXT NOT NULL, revision INTEGER NOT NULL)",
  );
  db.prepare("INSERT OR IGNORE INTO document VALUES(1,?,0)").run(JSON.stringify(seed));
  let address;
  const server = createServer({ requestTimeout: 15000, headersTimeout: 10000 }, async (req, res) => {
    const send = (status, body = "") => {
      res.writeHead(status, {
        "Content-Type": status === 200 && req.url === "/" ? "text/html; charset=utf-8" : "application/json",
        "Cache-Control": "no-store",
        "Referrer-Policy": "no-referrer",
        "X-Content-Type-Options": "nosniff",
        "Cross-Origin-Resource-Policy": "same-origin",
        "Content-Security-Policy":
          "default-src 'none'; frame-ancestors 'none'; frame-src 'self' about:; base-uri 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; font-src data:; connect-src 'self'; form-action 'none'",
      });
      res.end(body);
    };
    try {
      if (req.headers.host !== address || (req.headers.origin && req.headers.origin !== "http://" + address))
        return send(403);
      if (req.url === "/" && req.method === "GET") return send(200, page);
      if (req.url !== "/app") return send(404);
      if (req.headers.authorization !== "Bearer " + key) return send(401);
      if (req.method === "GET") {
        const { data, revision } = db.prepare("SELECT data,revision FROM document WHERE id=1").get();
        return send(200, JSON.stringify({ html, data: JSON.parse(data), revision }));
      }
      if (req.method !== "PUT") return send(405);
      if (req.headers["content-type"] !== "application/json") return send(415);
      let size = 0;
      const chunks = [];
      for await (const chunk of req) {
        size += chunk.length;
        if (size > limit + 1024) return send(413);
        chunks.push(chunk);
      }
      const { revision, data } = JSON.parse(Buffer.concat(chunks).toString("utf8"));
      if (!Number.isSafeInteger(revision) || !data || typeof data !== "object" || Array.isArray(data))
        return send(400);
      const value = JSON.stringify(data);
      if (Buffer.byteLength(value) > limit) return send(413);
      const saved = db
        .prepare("UPDATE document SET data=?, revision=revision+1 WHERE id=1 AND revision=?")
        .run(value, revision);
      if (saved.changes !== 1) return send(409);
      send(200, JSON.stringify({ revision: revision + 1 }));
    } catch {
      if (!res.headersSent) send(400);
    }
  });
  try {
    await new Promise((ok, fail) => {
      server.once("error", fail);
      server.listen(port, "127.0.0.1", ok);
    });
  } catch (error) {
    db.close();
    throw error;
  }
  address = "127.0.0.1:" + server.address().port;
  return {
    url: "http://" + address + "/#" + key,
    async stop() {
      const stopped = new Promise((done) => server.close(done));
      server.closeAllConnections();
      await stopped;
      db.close();
    },
  };
}

if (process.argv[1] && resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.umask(0o077);
  const app = await serve({
    html: readFileSync(new URL("app.html", import.meta.url), "utf8"),
    seed: JSON.parse(readFileSync(new URL("seed.json", import.meta.url), "utf8")),
    path: fileURLToPath(new URL("app.sqlite", import.meta.url)),
    port: Number(process.env.PORT ?? 0),
  });
  console.log("Private link on this machine: " + app.url);
}
