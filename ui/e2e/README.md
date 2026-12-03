# Browser test inventory

Run the same functional gate locally and in pull-request CI:

```sh
cd ui
npm ci
npx playwright install chromium
npm run test:functional
```

`ACTEON_UI_TEST_PORT=5184` selects another frontend port. The suite starts Vite;
no Acteon server, database, broker, or cloud credential is required. The shared
`fixtures.ts` supplies isolated API responses and rejects unregistered API
requests instead of forwarding them to a local backend. Specs override routes
to assert request bodies, credentials, decisions, and failure/retry behavior.
Uncaught browser exceptions fail the test. Server behavior has separate Rust
HTTP contract tests, including the approval and quota fixture cases.

Both Chromium desktop and mobile Chrome run every functional spec. The one
project-specific skip is the sidebar collapse test on mobile, where the
hamburger-menu interaction is exercised separately. Refresh, stream pause, and
theme controls run on mobile; old layout-bug skips were removed.

| Functional spec | Coverage |
| --- | --- |
| `accessibility.spec.ts` | Landmarks, labels, keyboard interaction, dialogs |
| `actions.spec.ts` | Audit filtering, populated records, detail and replay controls |
| `agent-services.spec.ts` | Governed task retries, observation, and stop contracts |
| `approvals.spec.ts` | Pending decisions, approve/reject requests, empty state |
| `bus-approvals.spec.ts` | Visible validation refusals and uncertain publication |
| `chains.spec.ts` | Populated execution lists, filters, navigation, empty state |
| `credential-context.spec.ts` | Credential changes and authenticated stream reconnects |
| `dashboard.spec.ts` | Metrics, charts, refresh, outcome navigation |
| `dispatch.spec.ts` | Form validation and dry-run request/response contract |
| `error-states.spec.ts` | API and network failures across admin pages |
| `event-stream.spec.ts` | Filters, status, pause/resume, empty stream |
| `navigation.spec.ts` | Navigation, command palette, governance and workforce contracts |
| `providers.spec.ts` | Provider state, detail controls, confirmation, empty state |
| `quota-contract.spec.ts` | Disabled creation, complete edits, custom windows and behaviors |
| `responsive.spec.ts` | Narrow-screen page and navigation layouts |
| `rules.spec.ts` | Populated rules, filtering, configured-directory reload |
| `settings.spec.ts` | Config sections and theme controls |
| `timeline.spec.ts` | Query bodies, validation, cancellation, pagination, keyboard submit |

The default configuration excludes only `*-screenshots.spec.ts`. New functional
specs are selected automatically; CI does not maintain a filename allowlist.
`npm run test:smoke` remains a smaller navigation-only command for quick checks.

## Documentation image capture

These five scripts write documentation assets and are excluded from the
functional gate: `chain-definition-screenshots.spec.ts`,
`compliance-screenshots.spec.ts`, `playground-screenshots.spec.ts`,
`sub-chain-screenshots.spec.ts`, and `template-screenshots.spec.ts`.
They use their own visual fixtures. Run them separately when updating images:

```sh
npm run test:visual -- --list
npm run test:visual -- compliance-screenshots.spec.ts
```

The visual configuration builds the UI and starts the production preview on
`http://localhost:4173`, matching the scripts' capture URL. It does not reuse an
existing server. Capture writes PNGs under documentation asset directories;
review those files before including them in a change. Visual capture is not a
substitute for the functional assertions above.

CI uploads `playwright-report/` and `test-results/` even after failure. Tests
capture failure screenshots and traces on the first retry. To inspect locally:

```sh
npx playwright show-report
npx playwright show-trace test-results/<failed-test>/trace.zip
```
