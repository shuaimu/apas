## 1. Owner and machine

- [x] 1.1 Add owner-scoped server routing with connection binding, resource limits and authorization tests.
- [x] 1.2 Add the explicit CLI setup and foreground app host with account-scoped storage and reconnect handling.
- [x] 1.3 Support local connect and disconnect commands with account isolation, hidden secret input and explicit GitHub repositories.

## 2. Builder and verification

- [x] 2.1 Implement the portable template, isolated preview, persistent data bridge and browser checks.
- [x] 2.2 Connect user-owned model providers and implement bounded generation, repair, progress, cancellation and usage.
- [x] 2.3 Persist app requirements, attempts, evidence and versions with conflict and restart recovery.

## 3. Release and workspace

- [x] 3.1 Export verified source and run a private, stoppable loopback deployment with independent SQLite data.
- [x] 3.2 Add explicit draft-only GitHub publication with destination checks and recovery for uncertain writes.
- [x] 3.3 Build the responsive Apps workflow and navigation, including owner connections, creation, preview, feedback, source, checks, versions and delivery.
- [x] 3.4 Allow owner edits to the current version's TSX and CSS with the same browser checks and no model calls.

## 4. Acceptance

- [x] 4.1 Exercise a feedback app on a local stack with a controlled model, three changes, regression repair, data retention, restore, independent export, local deployment and a simulated GitHub service.
- [x] 4.2 Check phone and desktop layouts, authorization, failure handling, existing project regressions and setup docs. Record operational limitations.

## Verification

Local Linux checks on 2026-12-20 and 2026-12-21 used Node.js 24.15.0.

- The locked Rust workspace passed 1,425 tests with 2 ignored. The CLI
  passed 697, the server 604 and shared 124. The static x86_64 musl
  release CLI built and ran the Apps integration test.
- All 23 app-host tests passed. They covered browser isolation, stale
  saves, lost replies, restart, changing credentials, bounded repairs and
  delivery. A separate PTY check exercised hidden key input and echo
  restoration. The server tests included missing, suspended, device and
  wrong-owner credentials, plus a disconnect with an outstanding request.
- The production Next.js build, type checks and all 1,772 web tests in
  147 files passed. Both package managers ran the full test suite. ESLint
  reported the three existing React Hooks warnings in the share page,
  AutonomousJobPolicyEditor and TabbedView, with zero errors.
- Local nginx with a test certificate served all 11 checked routes,
  including the root, login, machines, share, admin and Apps pages. All
  34 referenced assets loaded. Health returned 200 and an unsigned host
  list request returned 401. Chromium authenticated over WSS, rendered
  live PTY output and navigated from Projects to Apps. The two-instance
  interactive CLI exercise used stand-in providers and covered concurrent
  work, stop, resume, manual input, interruption and server restart.
- The browser exercise used a fresh server, account and Apps setup. A
  controlled local model supplied a feedback board, then search, total
  votes and an option to hide completed requests. The total-votes
  candidate broke the New request action. Its earlier test failed and
  the repair succeeded. Version 4 passed five interactions on both
  1280×800 and 375×812 layouts. The workspace ran at 320, 390, 768,
  1024 and 1440 pixels with touch, dark mode and a simulated keyboard.
  Saved records survived reload, restore and host restart. Stop, source
  edits, a rejected edit and an example without a model also passed.
- Changing GitHub credentials initially reset the entire Release view.
  The revised view resets the GitHub confirmation separately. Unit and
  browser checks confirmed that an open local link stays visible and
  routine status requests exclude it.
- The downloaded ZIP started independently. A clean install and rebuild
  reproduced the verified HTML byte for byte. The rebuilt app retained
  edits through restart, rotated its private link and rejected a stale
  desktop save after phone edits. Saved preview records were absent from
  the model requests and archive. A simulated GitHub API backed by a
  temporary Git repository created one local branch and received one
  draft request. All 11 files matched the ZIP, the base branch stayed
  unchanged, Git object validation passed and a duplicate was blocked.

## Dependency checks

The original web npm audit reported one critical
[Vite advisory](https://github.com/advisories/GHSA-p4f5-76q4-ffq7) and one moderate
[semver advisory](https://github.com/advisories/GHSA-rfgr-cjwv-66j6).
Both lockfiles now resolve Vite 8.3.7 from 8.3.6 and semver 6.3.2 and
7.8.6 from 6.3.1 and 7.8.5. The direct Vite minimum is 8.3.7. Its
Rolldown dependency and platform packages moved from 1.2.16 to 1.2.19,
including optional WebAssembly support.

Clean npm and frozen pnpm 10.28.0 installs used the checked-in locks with
install scripts disabled. Both full web audits reported zero findings,
as did npm for the protocol runtime, app host and example export.
This remediation required no override changes. The existing scoped
constraints keep the typography selector parser, Vite's esbuild, the
React Hooks linter's Zod and TypeScript ESTree's minimatch at reviewed
versions. The pnpm graph also retains its js-yaml security floor.

## Operational limits

Hosted model responses and GitHub were simulated. These checks used no
paid account, external push or live pull request. Chromium emulation
leaves hardware keyboards, physical phones and macOS unverified. The
initial stack provides a single-user app with a bounded document and
private loopback deployment. No production rollout, worker qualification,
recurring execution or policy change took place.
