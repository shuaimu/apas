import { randomUUID } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { strToU8, zipSync } from "fflate";
import { check, Problem } from "./store.mjs";
import { serve } from "./server.mjs";
import { readJSON } from "./providers.mjs";

const template = (name) => readFileSync(new URL(name, import.meta.url), "utf8");
const deps = JSON.parse(template("package.json")).dependencies;
const pretty = (value) => JSON.stringify(value, null, 2) + "\n";

export function files(version) {
  const { source, html } = version;
  return {
    "App.tsx": source.tsx,
    "styles.css": source.css,
    "app.html": html,
    "seed.json": pretty(source.seed),
    "checks.json": pretty(source.checks),
    "server.mjs": template("server.mjs"),
    "preview.mjs": template("preview.mjs"),
    "compile.mjs": template("compile.mjs"),
    "package.json": pretty({
      name: "my-app",
      private: true,
      type: "module",
      engines: { node: ">=24" },
      scripts: { start: "node server.mjs", build: "node compile.mjs" },
      devDependencies: { esbuild: deps.esbuild, react: deps.react, "react-dom": deps["react-dom"] },
    }),
    ".gitignore": "app.sqlite*\nnode_modules/\n.env*\n",
    "README.md": `# Your web app

Version ${version.number} was checked on a desktop and phone layout in APAS.

Use Node.js 24 or newer. Run \`node server.mjs\` here to start the checked build.
Open the private link it prints on this machine. Anyone with the link on this
machine can read and change the app's data. Stop with Ctrl+C. The link changes
on restart. Set PORT to choose a loopback port.

Data lives in app.sqlite beside these files. Back up the database before
changing the app. Keep it out of version control. A new database starts from
seed.json. The app uses a single JSON document with a 128 KiB limit.

Edit App.tsx and styles.css, then run \`npm install --ignore-scripts\` and
\`npm run build\` to replace app.html. Restart the server after rebuilding.
The default React component receives data and save(nextObject). Only React
imports are supported. The interaction checks are listed in checks.json.

Review generated code before use. This is a private single-user service.
Public access, production security and multi-user accounts need separate work.
`,
  };
}

function archive(version) {
  const entries = Object.entries(files(version)).map(([name, content]) => [name, strToU8(content)]);
  return { zip: Buffer.from(zipSync(Object.fromEntries(entries))).toString("base64") };
}

function commit(value) {
  check(typeof value === "string" && /^[a-f0-9]{40}$/.test(value), "GitHub returned an invalid commit or tree.");
  return value;
}

export class Delivery {
  active = new Map();
  busy = new Set();
  connection = new AbortController();
  constructor(home, store, readGithub, fetcher) {
    this.home = home;
    this.store = store;
    this.readGithub = readGithub;
    this.fetcher = fetcher;
  }

  current(id) {
    return this.active.get(id)?.release ?? null;
  }

  interrupt() {
    this.connection.abort();
    this.connection = new AbortController();
  }

  async handle(command) {
    const { action, id, version } = command;
    const { signal } = this.connection;
    const verified = this.store.version(id, version);
    if (action === "export") return archive(verified);
    check(!this.busy.has(id), "Another delivery action is in progress.");
    check(command.confirm === version, "Confirm the exact version for this action.");
    this.busy.add(id);
    try {
      if (action === "undeploy" || action === "deployment_link") {
        const deployed = this.active.get(id);
        check(
          deployed && deployed.release.id === command.release && deployed.release.version === version,
          "This deployment changed. Refresh the app.",
        );
        // Never include the bearer link in normal status, history or
        // deployment receipts. Only reveal it for this running instance.
        if (action === "deployment_link") return { url: deployed.server.url };
        await deployed.server.stop();
        this.active.delete(id);
        return { stopped: true };
      }
      if (action === "publish" && command.reconcile === true) {
        return await this.publish(verified, command.repository, command.githubRevision, true);
      }
      const app = this.store.app(id);
      check(
        !app.active && app.current === version && app.revision === command.revision,
        "The active version changed or is still building. Refresh before releasing.",
      );
      if (action === "publish")
        return await this.publish(verified, command.repository, command.githubRevision, false);
      check(action === "deploy", "Unknown release action.");
      check(!this.active.has(id), "Stop the running deployment first.");
      check(this.active.size < 8, "Stop another local deployment before starting this one.");
      const server = await serve({
        html: verified.html,
        seed: verified.source.seed,
        path: join(this.home, id + ".sqlite"),
      });
      if (signal.aborted) {
        await server.stop();
        throw new Problem("Connection lost before deployment was confirmed.");
      }
      const release = { id: randomUUID(), version };
      this.active.set(id, { release, server });
      return release;
    } finally {
      this.busy.delete(id);
    }
  }

  async close() {
    await Promise.all([...this.active.values()].map(({ server }) => server.stop()));
    this.active.clear();
  }

  async publish(version, repository, revision, reconcile) {
    const github = this.readGithub();
    check(github?.repositories.includes(repository), "Choose a repository configured by the app host owner.");
    check(github.revision === revision, "GitHub connection changed. Review the destination and confirm again.");
    const branch = "apas/app-" + version.app + "-v" + version.number;
    const previous = this.store.published(version, repository);
    const signal = AbortSignal.any([this.connection.signal, AbortSignal.timeout(30000)]);
    const api = async (route, body) => {
      check(!signal.aborted, "GitHub publication interrupted. Check the recorded branch before trying again.");
      check(this.readGithub() === github, "GitHub connection changed. No more requests were sent.");
      try {
        const response = await this.fetcher("https://api.github.com/repos/" + repository + route, {
          method: body ? "POST" : "GET",
          signal,
          redirect: "error",
          headers: {
            Authorization: "Bearer " + github.token,
            Accept: "application/vnd.github+json",
            "Content-Type": "application/json",
            "User-Agent": "APAS-Apps",
          },
          body: body ? JSON.stringify(body) : undefined,
        });
        if (!response.ok) {
          await response.body?.cancel();
          throw new Problem(
            "GitHub returned HTTP " + response.status + ". Check the repository, permissions and initial commit.",
          );
        }
        return await readJSON(response, 2 * 1024 * 1024);
      } catch (error) {
        if (error instanceof Problem) throw error;
        throw new Problem("GitHub did not confirm the request.");
      }
    };
    const record = (pr, sha, base) => {
      check(
        pr?.head?.sha === sha &&
          pr.head.ref === branch &&
          pr.base?.ref === base &&
          pr.head.repo?.full_name?.toLowerCase() === repository.toLowerCase() &&
          pr.base.repo?.full_name?.toLowerCase() === repository.toLowerCase() &&
          Number.isSafeInteger(pr.number) &&
          pr.number > 0 &&
          (reconcile || pr.draft === true),
        "Could not confirm this draft against the verified revision.",
      );
      const url = "https://github.com/" + repository + "/pull/" + pr.number;
      this.store.publication(version, repository, "published", url);
      return { url, branch };
    };
    if (reconcile) {
      check(previous?.state === "uncertain" && previous.commitSha, "No unresolved branch for this version.");
      const query = new URLSearchParams({ state: "all", head: repository.split("/")[0] + ":" + branch });
      const matches = await api("/pulls?" + query);
      check(
        Array.isArray(matches) && matches.length === 1,
        "No unique PR found. Inspect the recorded branch on GitHub.",
      );
      return record(matches[0], previous.commitSha, previous.base);
    }
    check(!previous, "Publication already requested. Inspect the recorded branch.");
    const repo = await api("");
    check(
      repo.full_name?.toLowerCase() === repository.toLowerCase() && !repo.archived && repo.default_branch,
      "GitHub repository is missing, renamed or archived.",
    );
    const base = repo.default_branch;
    const parent = commit(
      (await api("/git/ref/heads/" + base.split("/").map(encodeURIComponent).join("/"))).object?.sha,
    );
    const baseTree = commit((await api("/git/commits/" + parent)).tree?.sha);
    const tree = Object.entries(files(version)).map(([name, content]) => ({
      path: "apps/" + version.app + "/" + name,
      mode: "100644",
      type: "blob",
      content,
    }));
    // Unreferenced objects cannot publish code. Reserve durably before the
    // first visible ref mutation. Never force-push or automatically retry.
    const treeSha = commit((await api("/git/trees", { base_tree: baseTree, tree })).sha);
    const sha = commit(
      (
        await api("/git/commits", {
          message: "Add verified app " + version.app + " v" + version.number,
          tree: treeSha,
          parents: [parent],
        })
      ).sha,
    );
    check(!signal.aborted, "GitHub publication interrupted before creating the branch.");
    this.store.transaction(() => {
      this.store.reservePublication(version, repository, branch);
      this.store.publicationRef(version, repository, sha, base);
    });
    try {
      const ref = await api("/git/refs", { ref: "refs/heads/" + branch, sha });
      check(ref.object?.sha === sha && ref.ref === "refs/heads/" + branch, "Unexpected branch response.");
      const pr = await api("/pulls", {
        title: "Review app " + version.app + " v" + version.number,
        head: branch,
        base,
        draft: true,
        body:
          "APAS checked desktop and phone layouts. Review the source and test flows under apps/" +
          version.app +
          "/.",
      });
      return record(pr, sha, base);
    } catch {
      this.store.publication(version, repository, "uncertain");
      throw new Problem(
        "GitHub publication is unconfirmed. Check GitHub for branch " + branch + " before any further action.",
      );
    }
  }
}
