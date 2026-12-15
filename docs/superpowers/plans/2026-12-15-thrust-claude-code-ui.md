# Thrust UI implementation plan for Claude Code

2026-12-15 · Windows baseline 2.1.347 · Proposed work, no runtime changes

## Product decisions

Keep the ordinary Claude conversation as home. Show one quiet line above the composer while a board is active. Let a click expand it into a board pane. Use the upper edge of the pane for its title and tabs. The original mockup's fixed header above the whole conversation is unavailable through the tested native API. Preserve the host prompt, ordinary scrolling, permission dialogs and other plugins. No shell wrapper or extra service at startup.

Give each agent one execution owner. Opening another view must never start another worker, claim a task, reset its clock, add a model turn or double-count cost. A decision fork is deliberately separate. Keep routine fixes and verified merges moving while decisions wait. Only actual user decisions count toward Inbox. Treat the v2 gallery as visual direction. The browser demo's synthetic conversations, timers and popup sharing are not Claude integration tests.

## Evidence and constraints

| Capability | Evidence | Shipping behavior |
|---|---|---|
| Persistent summary | Live Windows terminal, existing mod, 80×24. The plugin band hid and returned with Ctrl+X then Ctrl+A. | One AbovePrompt row. User collapse and surveys win. No row on an empty repo. |
| Expanded board | Live /thrust-board pane opened inline above the prompt. [Mod interface](https://code.claude.com/docs/en/plugins/mods/interface) documents the right dock in wide fullscreen terminals and inline fallback. | Open on explicit input. Respect host sizing, user resizing and placement refusal. Request full placement for the graph or long form only on user action. Test full and dock separately. |
| Fixed top of transcript | TypeScript probe against the host-generated 2.1.347 declarations rejected placement "top" and render site "AboveTranscript". PaneOpenArgs offers full or widget as placement requests. | Do not offer a nonfunctional pinned-top toggle. If a literal top panel becomes essential, evaluate an optional separate terminal split above Claude with its own renderer. Keep it outside the default installation. |
| Local agent inspection | Type-checked agent.list, session.messages with agentId and last, ui.view with agentId and empty view. [Claude subagents](https://code.claude.com/docs/en/sub-agents) covers native transcript interaction. | Use a person-initiated press to open a native agent. Explicit Main chat action calls ui.view({}). Check deny and actual view before changing target. Do not promise global Escape. |
| Native attachment | Local claude.cmd attach --help and [Agent view](https://code.claude.com/docs/en/agent-view) cover attaching to a Claude-managed background session. Detaching leaves the job running. | Only eligible background sessions with verified identity. Concurrent interactive attachments and window closure need live proof. No documented attachment of a local subagent by agentId. |
| Active foreground or headless process | [Manage sessions](https://code.claude.com/docs/en/sessions) warns concurrent resumes can lose conversation history. Thrust uses -p, stream-json and --session-id in crates/thrust/src/runner/spawn.rs. | Never run a second --resume against an active transcript. A session UUID alone does not establish attachability. Keep current headless supervision and scope protections. |
| Message routing | Type-checked session.send with agentId or sessionId. The installed SessionSendResult defines success as queued. The engine can resume completed subagents on send. | Resolve active recipients at send time. Explicit confirmation for restarting any completed agent. No automatic resume on viewing. |
| Decision branches | [Session branching](https://code.claude.com/docs/en/sessions) documents --fork-session and /branch. They copy conversation history and allocate a new ID. | Default to a short, isolated decision discussion. Offer full-history branching only as a separate explicit option. A conversation fork does not isolate filesystem writes. |

Baseline checked with claude.cmd on Windows. Bare claude resolved to an extensionless System32 file here. The npm shim worked. Plugin validation, all 13 baseline tests and tsc --noEmit passed. The live session refreshed the ignored declarations from 2.1.346 to 2.1.347. The plugin showed its missing-binary state even though target/release/thrust.exe exists. Before feature work, set binaryPath in a test configuration or prepend the release directory to the test process PATH only. Distinguish a missing executable from a failed launch, timeout, schema mismatch and a DB error. No real worker, paid turn, attachment or decision branch was started in this check.

For repeatability, load the mod with claude.cmd --plugin-dir ./plugins/thrust-board-ui and inspect plugins/thrust-board-ui/.claude-plugin/types/claude-code/index.d.ts. Look up RenderComponent, PaneOpenArgs, UiOpenResult, SiteView, AgentInfo, SessionSendResult, SessionMessagesResult, ui.key and process.open. Use the generated definitions for the supported build, never commit them. Recheck on host upgrades. [Mod overview](https://code.claude.com/docs/en/mods) describes plugin permissions and runtime constraints.

## Status, 2026-12-15 (Claude Code 2.1.347/2.1.348, Windows)

Feasibility results:

- Same-session attach: a second `claude attach <id>` on a managed background session disconnected
  the first terminal ("Session opened in another window"). Concurrent native attachment is a
  takeover, not a mirror. Shipping route: in-terminal `Open chat`/`Main chat` via `ui.view`, plus
  the optional Windows companion below.
- Companion window: `thrust ui viewer` opens a new console from a `$.process.open` child and
  exchanges line-framed text over the inherited pipes only (no socket, no daemon, no second
  Claude). Verified open/close through a local pipe. Not yet exercised during a permission dialog
  or a mod reload; it is behind an explicit `↗ New window` press and Windows-only.
- Fixed top placement remains unavailable; the band and pane are the native surfaces.

Delivered: sections 1 (`thrust ui snapshot`, with per-board counts), 2 (band, Sessions, Map, Inbox,
Options, Boards, agent view), 3 (`@` routing with per-recipient results), 4 (questions kept in
`meta`, apart from `msg inbox`; proposals; structured task form with related-work check), the
section 5 merge approval/reject/retry actions guarded by task revision, and section 6's companion
and private decision discussion. Covered by `crates/thrust/tests/cli_ui.rs` and
`plugins/thrust-board-ui/hooks/panel.test.tsx`.

Redesign to the thrust-v2 mockups (`output/imagegen/thrust-v2`): `/thrust-board` and the band's
`↗ THRUST` open one full-window board (Esc steps back, then closes); `/thrust-board text` prints
the box-drawn table. Sessions aligns Agent · Task / Last output · Status · Wall · Est.; rows open
the Agent page (Activity · Changes · Usage), the Recovery page (five steps, attempt N/limit, stop
recovery), a Decision (branch → target, checks, discuss, fork) or task detail. Map draws dependency
chains. Options sets merge approval and recovery attempts (`thrust ui set`). Binary side: schema v8
(`run_sessions` tokens, cost and last text; `run_steps`), `thrust ui activity|changes|set|stop`,
snapshot `run`, `attempt`, `ui.fix_limit`, `ui.target`, and the stream parser's usage, cost and
tool-result summaries (`service::activity`).

TODO:

- **Window adapters.** `↗ Open in new window` and `↗ Fork decision` open a second console on
  Windows only (`thrust ui viewer`). Build adapters for macOS (Terminal/iTerm via a launch ticket
  and a Unix domain socket) and Linux (the user's terminal emulator, same socket), following the
  security rules in section 6. Until then those platforms open the same pages inside the board.
- **Spend wiring for headless workers.** `service::Activity` collects steps, tokens and cost from
  the stream; the runner still has to feed it: a `Session` field (`Activity::new(Some(&worktree))`),
  `activity.observe(&ev, Clock::now())` per event, and `record_activity(&svc, &run_session_id,
  &delta)` on each runner tick. Deferred to a board task after `runner-wire`, which owns
  `runner/mod.rs` and `runner/spawn.rs`. Until it lands, headless rows show `—` for spend.

Not done: section 5 runner-side bounded retry for transient worker failures (owned by the runner
board task), request-changes as a revision transition, named assignment (the form shows `Next available
worker` only),
and the performance measurements in the last section. Workers do not yet know to use
`thrust ui ask`; the skills need a line for it.

## Delivery sequence

Each numbered section is an independently reviewable change. Ship the native board without waiting for optional window support. Start the window feasibility tests in parallel with the read-only work before promising the window buttons.

### 0. Prove the uncertain boundaries

- [ ] Create a disposable repo and isolated THRUST_BOARD_DB with a shared and a worktree board. Include a worker, a verifier, a failed check, a manual approval and two tasks with similar names. Never run mutation tests against the user's live database.
- [ ] Exercise the populated band, explicit pane, collapsed band, full request, resize, closed pane and no-surface case. Capture actual e.props.placement, available rows, keyboard focus and open result. Test 80×24, 110×30, 144×40 and 180×50 in fullscreen and normal scrollback. The installed types describe 144/110 column floors for unrequested openings. Use returned placement in code, never hard-code a seat from width.
- [ ] On a disposable local agent, test clicking into and back out of a native view, draft restoration, fetching a bounded transcript, sending while busy and rejection after exit. Record whether a visible Main chat control remains accessible. Use the host's navigation if it suppresses the control.
- [ ] For the optional attachment test, start a dedicated managed background fixture in a separate test environment. Check claude agents --json, attach from a second terminal, then attempt a third attachment. Record mirror, refusal or takeover, compare transcript IDs, send a unique test marker once and detach. Verify no duplicated turn and continued life of the owner. Do not switch an existing foreground session into the background implicitly.
- [ ] Test whether a plugin child can exchange framed messages with a local Thrust client while the engine is busy, under reload, without focus and during a permission dialog. If sends are denied, ship a read-only viewer with Open here. Never bypass the host's permission UI.

Exit criterion — record the host/build and results per capability, including unavailable and untested states. Disable speculative routes by default.

### 1. Provide one bounded local read model

- [ ] Add a separate versioned command `thrust ui snapshot --board <id> --json` in crates/thrust/src/cli and a read service in crates/thrust/src/service/ui.rs. Preserve board map v1, CLI golden outputs, the MCP contract and old-plugin behavior. Use local repository discovery when board ID is absent. Provide an explicit switcher for multiple open boards with compact counts. Do not fetch remote content in a refresh.
- [ ] In one read transaction collect revision, board mode and approval policy, dependency edges, critical path, active tasks, latest attempt, merge state, fix chain, proposals and decision references. Use a monotonic revision covering non-event updates too. Support unchanged responses and bounded pages for completed rows. Keep status messages separate from control metadata.
- [ ] Model boardId, taskId, taskKey, attemptId, parentSessionId, agentId, runnerSessionId and managed background ID separately. Join claims and agent.started events in hooks/mod.rs, run_sessions and verified runtime IDs. Never infer identity from a role, label, title, time or an approximate name match. Unmapped rows remain inspectable with routing disabled.
- [ ] In plugins/thrust-board-ui/types and hooks, combine the snapshot with $.agent.list() metadata in memory. Preserve distinct task, agent and merge states. An automated check is a task node unless a real verifier session exists. Use role aliases for display only. Avoid listing one worker twice when it owns a fix.
- [ ] Each row shows task, clipped last visible output, state, elapsed wall time and estimated spend. Mark progress labels as progress if no output exists. Report unavailable values as an em dash. Freeze finished attempt times. Count overlapping work once in board elapsed time. Prefer host cost estimates, label partial coverage, never add agent subtotals to a session total that includes them. Add optional reported usage from the runner only when available. Keep cost separate from subscription billing.
- [ ] Fetch recent activity only on open, initially 20 rows with a hard byte cap. Page by cursor where supported. Keep output excerpts and tool summaries only. Exclude private reasoning, secrets and raw API payloads. Sanitize control sequences and use existing untrusted-content boundaries. Test truncation at terminal cell boundaries, including wide characters and emoji.

Exit criterion — old binaries still show the old map. New fixtures match their board counts, agent identity, costs and fix lineage. Read-only navigation neither creates a DB nor consumes messages.

### 2. Build the native surfaces

- [ ] Keep hooks/register.tsx as wiring. Separate data, state transitions, actions and rendering under hooks. Keep literal hook matchers compatible with plugin validation. Preserve /board with arguments for the existing skill, /thrust-board pane and the display-only map.
- [ ] Band example — `↗ Thrust  3/6 done · 2 running · 1 fixing · Inbox 2 · ~$1.00`. Drop optional segments before wrapping. On narrow screens retain progress and decisions. Clicking the badge opens Inbox. Hide empty badges. Suppress duplicate details when the pane is visible. Minimize closes the pane and keeps the summary. Hidden suppresses Thrust UI until explicitly reopened.
- [ ] Pane tabs are Sessions, Map, Inbox and Options. Wide mode aligns columns. Narrow mode uses two or three lines per agent with right-aligned time and spend. Cap the initial list at four plus overflow, group work by board, collapse completed attempts, and keep the selected ID stable while activity changes. Do not steal focus on errors.
- [ ] Sessions opens agent activity or task detail, then Changes summary and Usage. Keep an explicit Main chat action, return location and per-target draft. Verify native selection before addressing input. Use the host's own escape behavior and visible Back buttons. Provide keyboard equivalents and local commands when mouse handling is absent. Scope n, m and navigation to board focus. Never capture ordinary typing, Ctrl+C, permission responses or Claude's existing shortcuts.
- [ ] Map reuses thrust-core/src/map.rs. Draw dependency layers with critical path indicators, a selected detail line with all row fields and jump-to-owner. Use an indented dependency list when horizontal columns would truncate. Expose blockers, prerequisite and dependent navigation, related fixes and merges. No embedded full diff viewer.
- [ ] Options cover auto/compact/hidden display, density, visible rows, estimated spend, completion history and notification verbosity. Remember UI preferences locally. Read effective recovery and merge policies from the backend. Restrict policy changes to authorized users and supported board states.

Exit criterion — keyboard-only tour, mouse tour, resize, huge board, no board, stale snapshot and permission interruption work without losing the prompt draft or duplicating tabs.

### 3. Route messages without hijacking the Claude prompt

- [ ] Default unaddressed input to Claude's current native conversation. Use a board-owned Input with recipient chips for routed sends. Provide a dedicated /thrust-board message command as fallback. Do not steal Claude file mentions, modify pasted prompts or parse addresses from quoted code. Optional native prompt integration must pass collision tests before enabling.
- [ ] Resolve explicit @w2, @w5, @planner, @verifier, @workers, @all and @main against the selected board. Show an editable recipient preview, disambiguate duplicates, expand groups to live members, deduplicate by canonical identity and exclude self from broadcasts. Freeze the selected IDs on submit. If membership or ownership changed, ask for reselection. No matching address must never become a broadcast.
- [ ] Use $.session.send({to:{agentId},text}) for verified local recipients and {sessionId} for a reachable session. For main, return to the correct view and offer an editable draft with $.prompt.fill after checking existing text. Submit a model turn only on an explicit send. Native peer messages are not user approvals. A decision reply links to its source and stays open until resolved.
- [ ] For headless workers use targeted Thrust messages only when supported. Verify when the worker actually polls. If the worker cannot receive input during the current turn, show queued for next pickup or unavailable. Do not promise live delivery to -p. Never silently switch transports after an ambiguous result.
- [ ] Record a batch ID and per-target outcome. Distinguish pending, queued, failed, unknown and acknowledged. A positive native return means queued only. Retry only failed recipients, never resubmit a successful group. Keep unrelated drafts separate and avoid waking completed workers. Show the potential cost of sending to multiple models.

Exit criterion — a two-worker send with one offline has one success, one actionable failure and no extra turn in main. Tests cover cancel, ambiguous handles, overlapping groups, ended agents and stale ownership.

### 4. Build the user decision inbox and task creation

- [ ] Keep user decisions separate from service/messages.rs. The existing msg inbox CLI advances a session cursor. Neither listing decisions nor refreshing the board may run it. Reuse authoritative proposal, merge and task records. Append a schema migration in thrust-store/src/schema.rs for questions, resolutions, recommendation references and revision checks where extra state is needed. Follow the existing migration and compatibility policy.
- [ ] Key threads by board, source kind, root task or decision ID and incident generation. Combine duplicates through retries. Opening marks seen only. Count unresolved decisions, never ordinary progress, read receipts or active automatic fixes. Resolve a stale question when its source is fixed, canceled or superseded. Require a new revision check before acting on a previous recommendation.
- [ ] Needs you contains explicit questions, approvals, proposals, exhausted recovery and genuine permission issues. Recovering and Resolved are collapsed. A decision shows affected work, source, concise evidence, recommendation if available, Discuss with main and a context-specific action. Host permissions link back to their native prompt. No answer in chat substitutes for that prompt.
- [ ] Add New task as a button and scoped n shortcut. Structured form uses title, acceptance, write scope, dependency keys and optional key. Run task related, offer amend or separate-with-reason, validate scope and graph at commit. Pass explicit board and session identity. Use task add for planners, task propose with reason for workers. Route acceptance and dismissal through the existing proposal lifecycle. Keep task creation separate from launching a paid worker.
- [ ] Quick entry requests a planner draft on explicit submission, shows that it uses a turn, and allows editing before commit. Do not infer an approved scope from free text. Initially use existing next-eligible-worker claiming. Only enable named assignment after adding reservation expiry, claim enforcement and reassignment tests. Show a true unassigned state.
- [ ] Validate every write in Rust, including caller role, revision, active board and ownership. Use typed argv or structured stdin for free text, never concatenate commands. A stale response refreshes the item and preserves edits.

Exit criterion — multiple viewers cannot resolve the same revision twice. A proposal and an agent question remain visible after a worker reads its messages. A new task appears in Sessions and Map with correct dependencies.

### 5. Recovery and review with minimal interruption

| Event | First response | Escalation |
|---|---|---|
| Shared verify failed | Existing verify.rs returns the task to its claimant. Deliver bounded evidence and request a fresh submission while the worker is alive. | Missing claimant or exhausted retry budget. |
| Worktree conflict or attributable failed check | Existing merge/runner.rs creates a linked fix on the worktree. Claim once, verify again, close the chain after landing. | Existing two-generation ceiling, unsafe worktree or unresolved ownership. |
| Base branch failing | Preserve the existing board merge pause. Re-evaluate on target change. | One incident for the failing base. Keep unrelated work eligible. |
| Agent timeout or crash | Reuse runner recovery. Add a bounded retry for classified transient failures after checking process exit, claim, worktree and saved changes. | Repeated failure, uncertain side effects or unrecoverable state. |
| Plan limit | Respect existing pause and reset time. | Escalate only if action is required. Never bypass usage or billing protections. |
| Explicit approval or missing authority | Pause only the affected action where possible. | User or host approval remains mandatory. |

- [ ] Keep recovery in Rust so closing the pane cannot stop it. Preserve user pauses, cancellation and the runner's shutdown contract. Use durable attempt counters across restarts keyed to incident/root, bounded backoff, a maximum elapsed time and explicit spend policy where measurement exists. Do not reset counters through repeated automatic task retry. Halt when the same failure repeats without progress. Unknown spend cannot enforce a hard monetary cap.
- [ ] Show the actual stage and attempt count, latest evidence tail, owner, next automatic step and optional intervention. Never show a fictional percentage or full-log link when only a tail exists. Current shared verification retains 2,000 characters. Add a recovery-specific pause/resume operation before showing those controls. Keep task cancellation separate.
- [ ] Default to existing automatic worktree merges when configured. Keep manual mode manual. Show a short changes summary, verification result and relevant recommendation. Approval requeues validation through merge approve. A rejection requires a reason and can fail the task. Request changes needs an explicit revision transition or a message to the responsible agent. Do not map it to reject by accident. Separate migration approval in the mockup requires a future policy rule or an explicit decision request.
- [ ] Recheck claims and expected commit IDs before approving or landing. Keep tests, scope gates, dirty-tree protections and target checks intact. Persist a single audit event per intervention. Never let received message text authorize edits or weaken a gate.
- [ ] Track how many incidents resolve without user input, repeat failures, time to recovery, extra attempts and false escalations in local test reports. Measure autonomous success before estimating how often people will need to intervene.

Exit criterion — an injected failure either heals or produces one decision within the configured budget. Other eligible work proceeds. A closed UI, process restart or duplicate click produces no extra fix or merge.

### 6. Same-session windows and decision forks

| Row type | Open here | Open in another window |
|---|---|---|
| Native subagent of current Claude session | ui.view after a user press | Thrust companion to the same owner if the bridge passes tests. No second Claude process for that subagent. |
| Claude-managed background session | Show metadata and delivery controls | claude attach with exact verified job ID when available. If already attached and coexistence is unproven, offer the companion or focus the owner. |
| Thrust-run headless worker | Task activity, latest evidence and supported messages | Companion using run/session and task identity. Show limited history and actual delivery capability. |
| Completed, stale or unmapped row | Read-only history | No live attachment. Separate explicit restart if supported. |
| User decision | Discuss in main | New isolated discussion ID with source revision. Return a suggestion only. |

- [ ] Prototype a companion subcommand in the existing Rust binary, e.g. thrust ui watch. Use the existing local DB for reads. For native agent details, test $.process.open with a narrowly scoped child bound to the parent mod. Communicate with a separate terminal client over a same-user Windows named pipe or Unix domain socket, authorized per session. No network server, extra installation or background daemon. Start the bridge only when requested. If dependencies or size limits preclude it, keep native Open here and defer the mirror.
- [ ] Give the client only a bounded stream of sanitized status, visible messages and permitted tool summaries. Validate client identity and a short-lived launch ticket, immutable board/session/agent binding and message IDs. Keep secrets and message text out of process arguments. No arbitrary commands, general DB write access, model credentials or permission delegation. On disconnect, show stale/read-only and reconnect only to the original owner. Closing a viewer never stops a worker. On parent exit or reload retire the bridge and invalidate tickets.
- [ ] On Windows, detect [Windows Terminal](https://learn.microsoft.com/en-us/windows/terminal/command-line-arguments) and request a new window using wt.exe -w -1 with a trusted executable and validated argument list. Test paths containing spaces, quoting, missing terminal, unsupported host policy and failure to launch. Keep macOS/Linux launchers optional. Offer a copyable safe command or in-pane fallback. Never launch a terminal merely because an item arrived.
- [ ] Default fork context to a reviewed excerpt of the decision, requirements and evidence. Start a distinct discussion with its own ID and draft, no task claim, no inherited auto-approval and no write-capable tools. Validate the host can enforce the read-only tool policy before enabling live discussion. Otherwise offer an isolated local draft. Do not rely on prompt wording or a forked transcript for write isolation. No paid calls before user submission.
- [ ] Send recommendation to inbox writes the proposed text, fork ID and original decision revision after explicit input. It neither approves nor resolves. Handle multiple suggestions without overwriting them, stale parent revisions and close/discard. Do not send the private fork transcript to main. A full-history fork is opt-in and can be expensive. Verify launcher permissions and billing environment before implementing any Claude process spawn.

Exit criterion — opening a second view adds zero workers or model turns. A message sent once appears once in the original session. Disconnects cannot redirect input. A fork's messages remain private until return, and a stale recommendation cannot approve a newer item.

## Performance, tests and release

- [ ] Render from cached state only. Coalesce relevant tool, agent, message and turn events over an initial 200 ms window. One in-flight read per board plus at most one trailing read. Discard stale results on board switch. Use a visible-pane fallback poll for outside activity, initially 2 seconds while active and 15 seconds when idle. Throttle the summary separately. Stop hidden/detached polling and all timers on unload. Update elapsed time locally only for visible rows. No model-generated summaries on redraw.
- [ ] Establish baseline and measure cold start, redraw latency, DB reads and subprocess count, peak and steady memory with 0, 4 and 32 tasks, rapid tool bursts and long output. Compare against the current mod on Windows. Require bounded caches, no retained growth after repeated navigation, no process per frame and no additional model calls for viewing, filtering, resizing or local form validation. Confirm plain display-only commands leave usage unchanged. Actual work, messages, quick planning and AI forks may consume tokens.
- [ ] Maintain CLAUDE.md constraints including the release binary below 6 MB, Windows gate p95 at most 30 ms, no bundled runtime dependency, no hook-created DB and no credential access. Baseline local release artifact was 5,978,112 bytes, so run a fresh release size check before adding terminal infrastructure. Prefer a small existing-primitive renderer over a new framework. Document any dependency rationale.
- [ ] Add Rust fixtures in crates/thrust/tests for snapshots and migration, claims, permissions, merge and recovery races, runner stops and message idempotency. Extend the fake Claude runner for replayable failures and unavailable usage. Keep CLI map v1 and golden scenarios stable.
- [ ] Extend plugins/thrust-board-ui/hooks/register.test.tsx with rendered tree and action tests, focus denial, missing host methods, failed sends, duplicate deliveries, timer cancellation, stale views, Unicode and adversarial text. Test all UI paths from the tour, keyboard-only and pointer input. Use a real Claude terminal for focus, resizing, interactive delivery and attachment checks that mocks cannot establish.
- [ ] Run the following from the repository root, using the installed Claude launcher on each OS.

```powershell
claude.cmd plugin validate plugins/thrust-board-ui
claude.cmd plugin test plugins/thrust-board-ui
tsc.cmd -p plugins/thrust-board-ui --noEmit
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --workspace
cargo bench -p thrust --bench hook
cargo build --release
```

- [ ] Publish an updated plugin README, capability matrix and native screenshots. Document unavailable actions, keyboard behavior, manual approval semantics, optional window support, billing and the no-mod CLI fallback. Bump compatible binary and plugin versions together. Ship summary and read-only navigation first, then messaging and decisions, then bounded recovery. Enable the optional window routes only after their platform tests pass. Retain the original /board and basic map if a new capability is missing.

