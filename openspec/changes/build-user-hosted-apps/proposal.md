## Why

People using APAS can run an agent remotely but still have to assemble the app, run it, exercise its UI and decide what to ship. A user with a machine and a model account should be able to do that entire cycle from a phone or browser while keeping the app and its data.

## What Changes

- Add an opt-in app host started from the CLI. Connect it to the existing APAS server with its owner's account and keep model and GitHub credentials on that machine.
- Add an Apps workspace for creating a web app from a brief, trying it with persistent test data, refining it, comparing versions and restoring a previous version.
- Build from one React and TypeScript starter with a fixed Node and SQLite backend. Check candidates in a real browser and feed failures back for a limited number of repairs.
- Support portable source downloads, explicit draft PR publication and a separately approved deployment on the owner's machine.
- Preserve the existing project, pane and worker workflows, including all operational qualification requirements.

## Capabilities

### New Capabilities

- `user-hosted-apps` covers the app host, build lifecycle, private workspace and release actions.

### Modified Capabilities

None.

## Impact

APAS CLI setup, authenticated server routing, a small Node package on the owner's machine, the web app and tests. This adds no hosted inference, paid plan, hosted application service, automatic merge or recurring worker grant.
