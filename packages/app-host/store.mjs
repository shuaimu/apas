import { DatabaseSync } from "node:sqlite";
import { join } from "node:path";

// A Problem contains only text that may safely cross the owner connection.
// Driver, browser-launch and provider exceptions must stay local.
export class Problem extends Error {}
export function check(condition, message) {
  if (!condition) throw new Problem(message);
}

export function text(value, max, label) {
  check(
    typeof value === "string" && value.trim() && Buffer.byteLength(value) <= max,
    label + " is required and must fit in " + max + " bytes.",
  );
  return value.trim();
}

export function uuid(value) {
  check(
    typeof value === "string" && /^[a-f\d]{8}(-[a-f\d]{4}){3}-[a-f\d]{12}$/i.test(value),
    "Invalid app or request ID.",
  );
  return value;
}

export function documentJSON(value) {
  check(value && typeof value === "object" && !Array.isArray(value), "App data must be a JSON object.");
  const data = JSON.stringify(value);
  check(Buffer.byteLength(data) <= 128 * 1024, "App data exceeds the 128 KiB limit.");
  return data;
}

const stale = "This app changed. Refresh it before continuing.";
const now = () => new Date().toISOString();
const summary = "id, name, current, revision, updated, active";

export class Store {
  constructor(home) {
    this.db = new DatabaseSync(join(home, "studio.sqlite"));
    this.db.exec(`
      PRAGMA foreign_keys = ON;
      PRAGMA busy_timeout = 2500;
      CREATE TABLE IF NOT EXISTS apps (
        id TEXT PRIMARY KEY, name TEXT NOT NULL, brief TEXT NOT NULL,
        current INTEGER, revision INTEGER NOT NULL DEFAULT 0, active TEXT,
        data TEXT, dataRevision INTEGER NOT NULL DEFAULT 0, updated TEXT NOT NULL
      );
      CREATE TABLE IF NOT EXISTS runs (
        id TEXT PRIMARY KEY, app TEXT NOT NULL REFERENCES apps(id), record TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS runs_by_app ON runs(app);
      CREATE TABLE IF NOT EXISTS versions (
        app TEXT NOT NULL REFERENCES apps(id), number INTEGER NOT NULL,
        run TEXT UNIQUE NOT NULL REFERENCES runs(id), created TEXT NOT NULL, base INTEGER,
        summary TEXT NOT NULL, source TEXT NOT NULL, proof TEXT NOT NULL, html TEXT NOT NULL,
        PRIMARY KEY(app, number)
      );
      CREATE TABLE IF NOT EXISTS publications (
        app TEXT NOT NULL, version INTEGER NOT NULL, repository TEXT NOT NULL,
        branch TEXT NOT NULL, state TEXT NOT NULL, url TEXT, commitSha TEXT, base TEXT,
        PRIMARY KEY(app,version,repository),
        FOREIGN KEY(app,version) REFERENCES versions(app,number)
      );
    `);
    // The CLI holds this directory's exclusive lock. A previous process can
    // no longer be doing work. Keep the receipt and never resubmit it.
    for (const row of this.db.prepare("SELECT record FROM runs JOIN apps ON active=runs.id").all()) {
      this.finish(JSON.parse(row.record), "interrupted", "The app host restarted.");
    }
    this.db.exec("UPDATE publications SET state='uncertain' WHERE state='publishing'");
  }

  transaction(fn) {
    this.db.exec("BEGIN IMMEDIATE");
    try {
      const result = fn();
      this.db.exec("COMMIT");
      return result;
    } catch (error) {
      this.db.exec("ROLLBACK");
      throw error;
    }
  }

  list() {
    return this.db.prepare("SELECT " + summary + " FROM apps ORDER BY updated DESC,id").all();
  }

  app(id) {
    const app = this.db.prepare("SELECT " + summary + ", brief FROM apps WHERE id=?").get(uuid(id));
    check(app, "App not found on this machine.");
    return app;
  }

  detail(id, page = 0) {
    const app = this.app(id);
    check(Number.isSafeInteger(page) && page >= 0 && page < 100000, "Invalid history page.");
    const versions = this.db
      .prepare(
        `SELECT number, run, created, base, summary FROM versions
      WHERE app=? ORDER BY number DESC LIMIT 21 OFFSET ?`,
      )
      .all(id, page * 20);
    const runs = this.db
      .prepare("SELECT record FROM runs WHERE app=? ORDER BY rowid DESC LIMIT 13 OFFSET ?")
      .all(id, page * 12)
      .map((row) => JSON.parse(row.record));
    const publications = this.db
      .prepare(
        "SELECT version,repository,branch,state,url FROM publications WHERE app=? ORDER BY rowid DESC LIMIT 30",
      )
      .all(id);
    return {
      ...app,
      versions: versions.slice(0, 20),
      runs: runs.slice(0, 12),
      publications,
      more: versions.length > 20 || runs.length > 12,
    };
  }

  version(id, number) {
    check(Number.isSafeInteger(number) && number >= 1, "Select a verified version.");
    const row = this.db.prepare("SELECT * FROM versions WHERE app=? AND number=?").get(uuid(id), number);
    check(row, "This verified version does not exist.");
    return { ...row, source: JSON.parse(row.source), proof: JSON.parse(row.proof) };
  }

  preview(id, number) {
    const version = this.version(id, number);
    const row = this.db.prepare("SELECT current,data,dataRevision FROM apps WHERE id=?").get(id);
    return {
      ...version,
      data: JSON.parse(row.data),
      dataRevision: row.dataRevision,
      readOnly: row.current !== number,
    };
  }

  save({ id, version, dataRevision, data }) {
    check(Number.isSafeInteger(version) && Number.isSafeInteger(dataRevision), stale);
    const updated = this.db
      .prepare(
        `UPDATE apps SET data=?, dataRevision=dataRevision+1
      WHERE id=? AND current=? AND dataRevision=?`,
      )
      .run(documentJSON(data), uuid(id), version, dataRevision);
    check(updated.changes === 1, "Preview data changed on another screen. Reload the preview before editing.");
    return { dataRevision: dataRevision + 1 };
  }

  start(command, provider) {
    const { id, runId, attempts, action } = command;
    uuid(id);
    uuid(runId);
    const prompt = text(command.prompt, 8000, "App instructions");
    check(Number.isInteger(attempts) && attempts > 0 && attempts <= 3, "Choose one to three attempts.");
    return this.transaction(() => {
      check(
        !this.db.prepare("SELECT id FROM runs WHERE id=?").get(runId),
        "This request was already received. Refresh the app.",
      );
      if (action === "create") {
        check(
          !this.db.prepare("SELECT id FROM apps WHERE id=?").get(id),
          "This app already exists. Refresh Apps.",
        );
        this.db
          .prepare("INSERT INTO apps(id,name,brief,updated) VALUES(?,?,?,?)")
          .run(id, text(command.name, 120, "App name"), prompt, now());
      }
      const app = this.app(id);
      check(!app.active, "A build is already running for this app.");
      check(action === "create" || app.revision === command.revision, stale);
      const run = {
        id: runId,
        app: id,
        base: app.current,
        prompt,
        provider,
        attempts,
        attempt: 0,
        state: "building",
        started: now(),
        events: [],
        usage: [],
      };
      this.db.prepare("INSERT INTO runs(id,app,record) VALUES(?,?,?)").run(runId, id, JSON.stringify(run));
      this.db.prepare("UPDATE apps SET active=?, updated=?, revision=revision+1 WHERE id=?").run(runId, now(), id);
      return run;
    });
  }

  progress(run, message) {
    run.events.push({ time: now(), message: message.slice(0, 700) });
    this.db.prepare("UPDATE runs SET record=? WHERE id=? AND app=?").run(JSON.stringify(run), run.id, run.app);
  }

  finish(run, state, message, candidate) {
    this.transaction(() => {
      const app = this.app(run.app);
      check(app.active === run.id && app.current === run.base, stale);
      run.state = state;
      run.finished = now();
      if (candidate) {
        const { source, proof, html } = candidate;
        const { number } = this.db
          .prepare("SELECT COALESCE(MAX(number),0)+1 AS number FROM versions WHERE app=?")
          .get(app.id);
        this.db
          .prepare(
            `INSERT INTO versions(app,number,run,created,base,summary,source,proof,html)
          VALUES(?,?,?,?,?,?,?,?,?)`,
          )
          .run(
            app.id,
            number,
            run.id,
            run.finished,
            run.base,
            source.summary,
            JSON.stringify(source),
            JSON.stringify(proof),
            html,
          );
        this.db
          .prepare(`UPDATE apps SET current=?, data=COALESCE(data,?), dataRevision=dataRevision+1 WHERE id=?`)
          .run(number, documentJSON(source.seed), app.id);
        run.version = number;
      }
      this.progress(run, message);
      this.db
        .prepare("UPDATE apps SET active=NULL, updated=?, revision=revision+1 WHERE id=?")
        .run(run.finished, app.id);
    });
  }

  restore({ id, revision, version }) {
    const app = this.app(id);
    check(app.revision === revision && !app.active && app.current !== version, stale);
    this.version(id, version);
    this.db
      .prepare(`UPDATE apps SET current=?, revision=revision+1, dataRevision=dataRevision+1, updated=? WHERE id=?`)
      .run(version, now(), id);
    return this.detail(id);
  }

  reservePublication({ app, number }, repository, branch) {
    const result = this.db
      .prepare(
        `INSERT OR IGNORE INTO publications(app,version,repository,branch,state)
      VALUES(?,?,?,?,'publishing')`,
      )
      .run(app, number, repository, branch);
    check(
      result.changes === 1,
      "Publication already requested. Check the recorded branch on GitHub before taking further action.",
    );
  }

  publicationRef({ app, number }, repository, commitSha, base) {
    this.db
      .prepare("UPDATE publications SET commitSha=?,base=? WHERE app=? AND version=? AND repository=?")
      .run(commitSha, base, app, number, repository);
  }

  published({ app, number }, repository) {
    return this.db
      .prepare("SELECT * FROM publications WHERE app=? AND version=? AND repository=?")
      .get(app, number, repository);
  }

  publication({ app, number }, repository, state, url = null) {
    this.db
      .prepare("UPDATE publications SET state=?,url=? WHERE app=? AND version=? AND repository=?")
      .run(state, url, app, number, repository);
  }

  close() {
    this.db.close();
  }
}
