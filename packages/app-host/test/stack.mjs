// Integration fixture. Both APAS binaries run against throwaway storage. A
// loopback service exercises the real local-model adapter, including repair.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";
import { once } from "node:events";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir, homedir } from "node:os";
import { join, resolve } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { feedback } from "../feedback.mjs";

export async function eventually(read, seconds = 60) {
  const end = Date.now() + seconds * 1000;
  while (Date.now() < end) {
    const result = await read();
    if (result) return result;
    await delay(200);
  }
  throw new Error("Timed out waiting for the local app fixture");
}

function candidate(input) {
  const source = structuredClone(input.previous || feedback);
  const add = (title, step) => {
    source.summary = title;
    source.requirements += " " + title + ".";
    source.checks = step ? [step] : [];
  };
  if (input.request === "Add search") {
    source.tsx = source.tsx
      .replace(
        "const visible = items.filter",
        'const [search,setSearch]=useState("");\n  const visible = items.filter(i => i.title.toLowerCase().includes(search.toLowerCase())).filter',
      )
      .replace('setFilter("All");', 'setFilter("All");\n    setSearch("");')
      .replace(
        "<nav",
        '<div className="tools">\n      <input type="search" aria-label="Search requests" placeholder="Search requests…" value={search} onChange={e => setSearch(e.target.value)}/>\n    </div>\n    <nav',
      );
    source.css += `
.tools{display:flex;align-items:center;gap:10px;flex-wrap:wrap;margin-bottom:16px}
.tools input{flex:1 1 230px;margin:0;background:white;min-width:0}
.tools button{background:#e5ecec;color:#095b4d}
.tools button:hover{background:#d7e8e3}
`;
    add("Search titles", {
      name: "Search titles",
      steps: [
        { type: "fill", label: "Search requests", value: "CSV" },
        { type: "see", label: "Export the board as CSV" },
        { type: "missing", label: "Filter requests by status" },
      ],
    });
  } else if (input.request === "Show total votes") {
    source.tsx = source.tsx.replace(
      "</header>",
      '<span className="total">{items.reduce((sum,i)=>sum+i.votes,0)} votes</span></header>',
    );
    source.css += "\n.total{margin-left:auto;font-size:14px;color:#106355;letter-spacing:0;font-weight:600}";
    add("Show total votes", {
      name: "Count votes",
      steps: [
        { type: "click", label: "Vote for Export the board as CSV" },
        { type: "see", label: "34 votes" },
      ],
    });
    if (!input.correction) source.tsx = source.tsx.replace("New request", "Broken action");
  } else if (input.request === "Hide completed items") {
    source.tsx = source.tsx
      .replace(
        "const visible = items.filter",
        'const [hide,setHide]=useState(false);\n  const visible = items.filter(i => !hide || i.status !== "Done").filter',
      )
      .replace(
        "</div>\n    <nav",
        '  <button aria-pressed={hide} onClick={()=>{setHide(!hide);setFilter("All")}}>{hide?"Show all":"Hide completed"}</button>\n    </div>\n    <nav',
      )
      .replace("() => setFilter(f)", '() => {setFilter(f);if(f==="Done") setHide(false)}');
    add("Hide completed items", {
      name: "Hide completed",
      steps: [
        { type: "click", label: "Hide completed" },
        { type: "see", label: "Show all" },
        { type: "missing", label: "Filter requests by status" },
      ],
    });
  }
  return source;
}

async function closeProcess(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, "close");
  child.kill();
  const timer = setTimeout(() => child.kill("SIGKILL"), 12000);
  await done;
  clearTimeout(timer);
}

export async function startStack() {
  const root = mkdtempSync(join(tmpdir(), "apas-app-test-"));
  const bin = resolve(process.env.APAS_BIN_DIR || "../../target/debug");
  const port = Number(process.env.APAS_TEST_PORT || 0);
  const base = "http://127.0.0.1:" + port;
  assert(port > 0, "Use a free local APAS_TEST_PORT");
  const serverFile = join(root, "server.toml");
  const storage = process.env.APAS_TEST_HOST_DIR || join(root, "host");
  const cli = join(bin, "apas");
  const server = join(bin, "apas-server");
  assert.ok(existsSync(cli) && existsSync(server), "Build both APAS binaries first");
  mkdirSync(join(root, "home"), { mode: 0o700 });
  writeFileSync(
    serverFile,
    `[server]
host="127.0.0.1"
port=${port}
[database]
path="${join(root, "data", "test.db")}"
[auth]
jwt_secret="${randomBytes(32).toString("hex")}"
token_expiry_hours=2
self_signup_email_domains=["example.test"]
[summaries]
enabled=false
`,
  );
  const env = {
    HOME: join(root, "home"),
    USER: "fixture",
    TMPDIR: tmpdir(),
    PATH: process.env.PATH,
    RUST_LOG: "warn",
    PLAYWRIGHT_BROWSERS_PATH: process.env.PLAYWRIGHT_BROWSERS_PATH || join(homedir(), ".cache", "ms-playwright"),
    APAS_CONFIG: serverFile,
    APAS_CONFIG_DIR: join(root, "config"),
    APAS_APPS_HOME: storage,
    TOKIO_WORKER_THREADS: "3",
  };
  const calls = [];
  const model = createServer(async (req, res) => {
    let body = "";
    for await (const data of req) body += data;
    try {
      const payload = JSON.parse(body);
      const input = JSON.parse(payload.messages[1].content);
      assert.equal(payload.model, "fixture-builder");
      assert.equal(req.url, "/v1/chat/completions");
      calls.push(input);
      if (input.request === "Wait for stop") {
        await Promise.race([delay(15000, undefined, { ref: false }), once(res, "close")]);
        return res.end();
      }
      const output = JSON.stringify(candidate(input));
      res.writeHead(200, { "content-type": "application/json" });
      res.end(
        JSON.stringify({
          choices: [{ message: { content: output } }],
          usage: { prompt_tokens: 123, completion_tokens: 987 },
        }),
      );
    } catch {
      res.writeHead(400);
      res.end();
    }
  });
  let db, host;
  const close = async () => {
    await closeProcess(host);
    await closeProcess(db);
    model.closeAllConnections();
    model.close();
    rmSync(root, { recursive: true, force: true });
  };
  try {
    model.listen(0, "127.0.0.1");
    await once(model, "listening");
    const launch = (program, args, additional = {}) =>
      spawn(program, args, {
        cwd: root,
        env: { ...env, ...additional },
        stdio: ["ignore", "inherit", "inherit"],
      });
    db = launch(server, []);
    await eventually(async () => {
      assert.equal(db.exitCode, null, "Local server failed");
      return fetch(base + "/health").then(
        (res) => res.ok,
        () => false,
      );
    });
    const response = await fetch(base + "/auth/register", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ email: "owner@example.test", password: randomBytes(20).toString("hex") }),
    });
    assert.ok(response.ok, "Temporary account failed to register");
    const account = await response.json();
    const headers = { Authorization: "Bearer " + account.token, "Content-Type": "application/json" };
    const hosts = async () => {
      const result = await fetch(base + "/projects/apps", { headers });
      assert.ok(result.ok);
      return result.json();
    };
    if (!process.env.APAS_TEST_HOST_DIR) {
      const setup = launch(cli, ["apps", "setup"], { HOME: homedir() });
      const [status] = await once(setup, "exit");
      assert.equal(status, 0, "Setup failed");
    }
    const edit = async (args, secret = "") => {
      const prior = await hosts();
      const child = spawn(cli, ["apps", "--server", base, ...args], {
        env: { ...env, APAS_TOKEN: account.token },
        cwd: root,
        stdio: "pipe",
      });
      let log = "";
      for (const stream of [child.stdout, child.stderr])
        stream.on("data", (chunk) => {
          log += chunk;
        });
      child.stdin.end(secret + "\n");
      const [status] = await once(child, "close");
      if (secret) assert.ok(!log.includes(secret), "Local key leaked to the CLI output");
      assert.equal(status, 0, "CLI connection edit failed: " + log);
      assert.deepEqual(await hosts(), prior, "An edit must leave existing app hosts in place");
    };
    await edit(["connect", "openai", "--model", "test", "--id", "demo"], randomBytes(24).toString("hex"));
    await edit(["disconnect", "demo"]);
    await edit(["connect", "github", "--repo", "test/board"], randomBytes(24).toString("hex"));
    await edit(["disconnect", "github"]);
    await edit([
      "connect",
      "local",
      "--model",
      "fixture-builder",
      "--url",
      "http://127.0.0.1:" + model.address().port + "/v1/chat/completions",
    ]);
    const start = async () => {
      host = launch(cli, ["apps", "--name", "Studio laptop", "--server", base], {
        APAS_TOKEN: account.token,
      });
      return eventually(async () => {
        assert.equal(host.exitCode, null, "Apps CLI failed");
        return (await hosts())[0];
      });
    };
    let target = await start();
    const request = async (command) => {
      const res = await fetch(base + "/projects/apps/" + target.connection, {
        headers,
        method: "POST",
        body: JSON.stringify(command),
      });
      const result = await res.json();
      assert.ok(result.ok, result.error);
      return result.value;
    };
    const restart = async () => {
      const previous = target;
      await closeProcess(host);
      await eventually(async () => !(await hosts()).length);
      target = await start();
      assert.equal(previous.host, target.host);
      assert.notEqual(previous.connection, target.connection);
      return target;
    };
    const library = await request({ action: "list" });
    assert.equal(library.models.length, 1);
    assert.equal(library.models[0].id, "local");
    assert.deepEqual(library.repositories, []);
    return { account, root, calls, hosts, request, edit, restart, close };
  } catch (error) {
    await close();
    throw error;
  }
}
