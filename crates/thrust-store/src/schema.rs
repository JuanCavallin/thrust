//! Schema migrations. v1-v3 are byte-for-byte the Node plugin's (`packages/board-lite/src/schema.ts`
//! in zephyr-dev), so `sqlite_master` of a Rust-made file matches a Node-made one. Append-only:
//! never edit an entry, add a new one. The index + 1 is the schema version.

pub const MIGRATIONS: &[&str] = &[
    // v1
    r#"CREATE TABLE boards (
     id TEXT PRIMARY KEY, repo_root TEXT NOT NULL, title TEXT NOT NULL, status TEXT NOT NULL,
     verify_json TEXT, remote_json TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
   CREATE INDEX boards_repo ON boards(repo_root);
   CREATE TABLE tasks (
     id TEXT PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     key TEXT NOT NULL, title TEXT NOT NULL, acceptance TEXT NOT NULL,
     write_scope_json TEXT NOT NULL, depends_on_json TEXT NOT NULL, status TEXT NOT NULL,
     reason TEXT, claimed_by TEXT, agent_label TEXT, lease_expires_at TEXT, note TEXT,
     plan_json TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
     UNIQUE(board_id, key));
   CREATE TABLE events (
     board_id TEXT NOT NULL, seq INTEGER NOT NULL, at TEXT NOT NULL, type TEXT NOT NULL,
     task_id TEXT, session_id TEXT, data_json TEXT NOT NULL,
     PRIMARY KEY(board_id, seq));
   CREATE TABLE sessions (
     id TEXT PRIMARY KEY, repo_root TEXT NOT NULL, cwd TEXT, transcript_path TEXT, branch TEXT,
     started_at TEXT NOT NULL, last_seen_at TEXT NOT NULL, ended_at TEXT,
     last_read_msg INTEGER NOT NULL DEFAULT 0);
   CREATE TABLE evidence (
     id INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT NOT NULL, session_id TEXT,
     kind TEXT NOT NULL, ok INTEGER NOT NULL, data_json TEXT NOT NULL, at TEXT NOT NULL);
   CREATE INDEX evidence_task ON evidence(task_id);
   CREATE TABLE messages (
     id INTEGER PRIMARY KEY AUTOINCREMENT, board_id TEXT NOT NULL, from_session TEXT NOT NULL,
     to_session TEXT, body TEXT NOT NULL, at TEXT NOT NULL);
   CREATE INDEX messages_board ON messages(board_id);
   CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);"#,
    // v2: where `task done` was run, so verify can run in the claimant's worktree. Boards are
    // keyed by git common dir; v1 keys were the toplevel, whose common dir is `<toplevel>/.git`.
    r#"ALTER TABLE tasks ADD COLUMN review_worktree TEXT;
   ALTER TABLE tasks ADD COLUMN review_branch TEXT;
   ALTER TABLE tasks ADD COLUMN review_head TEXT;
   UPDATE boards SET repo_root = RTRIM(repo_root, '/') || '/.git' WHERE repo_root NOT LIKE '%.git';
   UPDATE sessions SET repo_root = RTRIM(repo_root, '/') || '/.git' WHERE repo_root NOT LIKE '%.git';"#,
    // v3: the session that created the board. NULL on boards that predate this column.
    r#"ALTER TABLE boards ADD COLUMN created_by_session TEXT;"#,
    // v4 (first Rust-only migration): claim tokens, board modes, the merge queue. Once applied,
    // the Node plugin refuses the file as newer than itself.
    r#"ALTER TABLE tasks ADD COLUMN claim_token INTEGER;
   ALTER TABLE boards ADD COLUMN mode TEXT NOT NULL DEFAULT 'shared';
   ALTER TABLE boards ADD COLUMN target_ref TEXT;
   ALTER TABLE boards ADD COLUMN merge_approval TEXT NOT NULL DEFAULT 'auto';
   CREATE TABLE merge_items (
     id TEXT PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     task_id TEXT NOT NULL, claim_token INTEGER NOT NULL, branch TEXT NOT NULL,
     head_sha TEXT NOT NULL, gate_sha TEXT, state TEXT NOT NULL,
     attempt INTEGER NOT NULL DEFAULT 1, fix_of TEXT, reason TEXT, runner_pid INTEGER,
     started_at TEXT, updated_at TEXT NOT NULL);
   CREATE INDEX merge_items_board ON merge_items(board_id, state);
   INSERT INTO meta (key, value) VALUES ('claim_seq', '0') ON CONFLICT(key) DO NOTHING;"#,
    // v5: the headless runner (`thrust run`). One `runs` row per runner process, one
    // `run_sessions` row per spawned session; `pid` is NULL until the child is spawned, and the
    // counters drive the interrupted/plan-limit requeue limits per task.
    r#"CREATE TABLE runs (
     id TEXT PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     pid INTEGER NOT NULL, started_at TEXT NOT NULL, ended_at TEXT, workers INTEGER NOT NULL);
   CREATE INDEX runs_board ON runs(board_id);
   CREATE TABLE run_sessions (
     id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id) ON DELETE CASCADE,
     task_id TEXT NOT NULL, pid INTEGER, worktree TEXT NOT NULL, started_at TEXT NOT NULL,
     ended_at TEXT, outcome TEXT, interruptions INTEGER NOT NULL DEFAULT 0,
     plan_limit_requeues INTEGER NOT NULL DEFAULT 0);
   CREATE INDEX run_sessions_run ON run_sessions(run_id);
   CREATE INDEX run_sessions_task ON run_sessions(task_id);"#,
    // v6: memory and proposals. Task proposals wait for the planner's word; repo memory is
    // quarantined until evidence promotes it, goes stale when its cited files change, and is
    // searched through the external-content `memory_fts` index kept in sync by triggers.
    r#"CREATE TABLE task_proposals (
     id TEXT PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     op TEXT NOT NULL CHECK(op IN ('add','update')), task_id TEXT, title TEXT, acceptance TEXT,
     write_scope_json TEXT, depends_on_json TEXT NOT NULL DEFAULT '[]', reason TEXT NOT NULL,
     proposed_by TEXT NOT NULL, proposed_from_task TEXT,
     status TEXT NOT NULL DEFAULT 'proposed'
       CHECK(status IN ('proposed','accepted','dismissed','duplicate')),
     duplicate_of TEXT, possible_duplicate_of TEXT, decided_by TEXT, decided_reason TEXT,
     decided_at TEXT, created_at TEXT NOT NULL);
   CREATE INDEX task_proposals_board ON task_proposals(board_id, status);
   CREATE INDEX task_proposals_session ON task_proposals(proposed_by, status);
   CREATE TABLE memory_items (
     id TEXT PRIMARY KEY, repo_root TEXT NOT NULL, origin_board_id TEXT NOT NULL,
     origin_task_id TEXT NOT NULL,
     kind TEXT NOT NULL CHECK(kind IN ('fact','convention','interface','gotcha')),
     title TEXT NOT NULL, body TEXT NOT NULL,
     status TEXT NOT NULL DEFAULT 'quarantined'
       CHECK(status IN ('quarantined','active','stale','rejected')),
     status_reason TEXT, proposed_by TEXT NOT NULL, reinforced INTEGER NOT NULL DEFAULT 0,
     promoted_at TEXT, stale_at TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL);
   CREATE INDEX memory_items_repo ON memory_items(repo_root, status);
   CREATE INDEX memory_items_task ON memory_items(origin_task_id);
   CREATE TABLE memory_citations (
     item_id TEXT NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE,
     path TEXT NOT NULL, blob_sha TEXT, PRIMARY KEY(item_id, path));
   CREATE VIRTUAL TABLE memory_fts USING fts5(
     title, body, content='memory_items', content_rowid='rowid');
   CREATE TRIGGER memory_items_ai AFTER INSERT ON memory_items BEGIN
     INSERT INTO memory_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
   END;
   CREATE TRIGGER memory_items_ad AFTER DELETE ON memory_items BEGIN
     INSERT INTO memory_fts(memory_fts, rowid, title, body)
       VALUES ('delete', old.rowid, old.title, old.body);
   END;
   CREATE TRIGGER memory_items_au AFTER UPDATE ON memory_items BEGIN
     INSERT INTO memory_fts(memory_fts, rowid, title, body)
       VALUES ('delete', old.rowid, old.title, old.body);
     INSERT INTO memory_fts(rowid, title, body) VALUES (new.rowid, new.title, new.body);
   END;
   CREATE TABLE memory_exposures (
     item_id TEXT NOT NULL REFERENCES memory_items(id) ON DELETE CASCADE,
     task_id TEXT NOT NULL, at TEXT NOT NULL, landed INTEGER NOT NULL DEFAULT 0,
     PRIMARY KEY(item_id, task_id));"#,
    // v7: a machine-checkable condition (`thrust_core::unblock`, normalized) that moves a blocked
    // task back to ready on its own. NULL unless the task is blocked with `--until`.
    r#"ALTER TABLE tasks ADD COLUMN unblock_when TEXT;"#,
    // v8: what a headless session is doing, for the board UI: spend so far, its last words, and
    // a bounded tail of tool steps (the service keeps the newest 40 per session).
    r#"ALTER TABLE run_sessions ADD COLUMN tokens_in INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE run_sessions ADD COLUMN tokens_out INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE run_sessions ADD COLUMN cost_usd REAL;
   ALTER TABLE run_sessions ADD COLUMN last_text TEXT;
   CREATE TABLE run_steps (
     id INTEGER PRIMARY KEY, session_id TEXT NOT NULL REFERENCES run_sessions(id) ON DELETE CASCADE,
     at TEXT NOT NULL, tool TEXT NOT NULL, summary TEXT NOT NULL, result TEXT);
   CREATE INDEX run_steps_session ON run_steps(session_id);"#,
    // v9 (the planner spec's "schema v8"; v8 went to run activity first): nested boards (the
    // task a child board expands, its depth, the re-evaluation generation), the cached
    // architecture map per repo and tree, and decisions raised on a board.
    r#"ALTER TABLE boards ADD COLUMN parent_task_id TEXT;
   ALTER TABLE boards ADD COLUMN depth INTEGER NOT NULL DEFAULT 0;
   ALTER TABLE boards ADD COLUMN reeval_generation INTEGER NOT NULL DEFAULT 0;
   CREATE TABLE arch_cache (
     repo_key TEXT, tree TEXT, json TEXT NOT NULL, created_at TEXT NOT NULL,
     PRIMARY KEY(repo_key, tree));
   CREATE TABLE decisions (
     id TEXT PRIMARY KEY, board_id TEXT NOT NULL, task_id TEXT, question TEXT NOT NULL,
     options TEXT NOT NULL, default_choice TEXT, verdict TEXT NOT NULL, one_way INTEGER NOT NULL,
     status TEXT NOT NULL, answer TEXT, why TEXT, created_at TEXT NOT NULL, answered_at TEXT);
   CREATE INDEX decisions_board ON decisions(board_id, status);"#,
    // v10: outcomes and the gate's record. One `task_outcomes` row per task once its merge item
    // lands or fails for good (`thrust_core::outcome`); verify results cached by repo, tree and
    // argv; each gate step of a merge item with its time; and the plan's optional fast `check`
    // argv on the board.
    r#"CREATE TABLE task_outcomes (
     task_id TEXT PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     key TEXT NOT NULL, outcome TEXT NOT NULL CHECK(outcome IN ('landed','failed')),
     attempts INTEGER NOT NULL DEFAULT 1, fix_of TEXT, gate_sha TEXT, reason TEXT,
     tokens_in INTEGER NOT NULL DEFAULT 0, tokens_out INTEGER NOT NULL DEFAULT 0, cost_usd REAL,
     started_at TEXT, at TEXT NOT NULL);
   CREATE INDEX task_outcomes_board ON task_outcomes(board_id, outcome);
   CREATE TABLE verify_cache (
     repo_key TEXT NOT NULL, tree TEXT NOT NULL, argv_json TEXT NOT NULL, ok INTEGER NOT NULL,
     ms INTEGER NOT NULL, at TEXT NOT NULL, PRIMARY KEY(repo_key, tree, argv_json));
   CREATE TABLE gate_steps (
     id INTEGER PRIMARY KEY, item_id TEXT NOT NULL REFERENCES merge_items(id) ON DELETE CASCADE,
     step TEXT NOT NULL, ok INTEGER NOT NULL, ms INTEGER NOT NULL,
     cached INTEGER NOT NULL DEFAULT 0, detail TEXT, at TEXT NOT NULL);
   CREATE INDEX gate_steps_item ON gate_steps(item_id);
   ALTER TABLE boards ADD COLUMN check_json TEXT;"#,
    // v11: the tiered gate and the worker's checks. `gate_rules` are command shapes a repo has
    // learned to allow or deny (with the evidence behind each), `gate_runs` every judged call,
    // `test_results` each test of a merge item's gate output, and `checkpoints` the ref a
    // task's attempt was saved under before it was retried or handed off.
    r#"CREATE TABLE gate_rules (
     id INTEGER PRIMARY KEY, repo_key TEXT NOT NULL, shape TEXT NOT NULL, verdict TEXT NOT NULL,
     source TEXT NOT NULL, clean_runs INTEGER NOT NULL DEFAULT 0,
     tasks INTEGER NOT NULL DEFAULT 0, strikes INTEGER NOT NULL DEFAULT 0,
     provenance_json TEXT NOT NULL, created_at TEXT NOT NULL, revoked_at TEXT,
     UNIQUE(repo_key, shape));
   CREATE TABLE gate_runs (
     id INTEGER PRIMARY KEY, repo_key TEXT NOT NULL, shape TEXT NOT NULL, tier TEXT NOT NULL,
     outcome TEXT NOT NULL, task_id TEXT NOT NULL, session_id TEXT NOT NULL,
     detail_json TEXT NOT NULL, at TEXT NOT NULL);
   CREATE TABLE test_results (
     merge_item TEXT NOT NULL, task_id TEXT NOT NULL, test_id TEXT NOT NULL,
     outcome TEXT NOT NULL, attempt INTEGER NOT NULL, duration_ms INTEGER,
     recorded_at TEXT NOT NULL);
   CREATE TABLE checkpoints (
     task_id TEXT NOT NULL, attempt INTEGER NOT NULL, ref_name TEXT NOT NULL, sha TEXT NOT NULL,
     reason TEXT NOT NULL, note_json TEXT NOT NULL, created_at TEXT NOT NULL,
     PRIMARY KEY (task_id, attempt));"#,
    // v12: contracts 2. `scaffolds` the file ops a plan's interfaces produced for a board (and
    // whether they landed), `judge_shadow` what the judge would have decided beside what was.
    r#"CREATE TABLE scaffolds (
     id INTEGER PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     plan_hash TEXT NOT NULL, ops_json TEXT NOT NULL, frozen_json TEXT NOT NULL,
     status TEXT NOT NULL, created_at TEXT NOT NULL, landed_at TEXT);
   CREATE INDEX scaffolds_board ON scaffolds(board_id);
   CREATE TABLE judge_shadow (
     id INTEGER PRIMARY KEY, board_id TEXT NOT NULL, task_id TEXT NOT NULL,
     subject TEXT NOT NULL, judged TEXT NOT NULL, actual TEXT NOT NULL,
     detail_json TEXT NOT NULL, at TEXT NOT NULL);
   CREATE INDEX judge_shadow_task ON judge_shadow(task_id);"#,
    // v13: per-session context. The cache split of a headless session's input, its peak context
    // size, its turn count and a downsampled context-size series (JSON array). All nullable:
    // NULL means the stream did not report it, never 0.
    r#"ALTER TABLE run_sessions ADD COLUMN cache_read_tokens INTEGER;
   ALTER TABLE run_sessions ADD COLUMN cache_creation_tokens INTEGER;
   ALTER TABLE run_sessions ADD COLUMN peak_ctx_tokens INTEGER;
   ALTER TABLE run_sessions ADD COLUMN turns INTEGER;
   ALTER TABLE run_sessions ADD COLUMN ctx_series_json TEXT;"#,
    // v14: learning. `failure_signatures` one row per (signature, task) a gate-red, infra or
    // refusal record named, with its failing tests and whether they were flaky;
    // `failure_resolutions` a task that hit a signature and landed: the sha, the paths it
    // changed (with their blobs then, to tell when they change again) and the tests that
    // flipped; `failure_exposures` which known failure a task was shown, once. Memory items
    // gain their evidence tier, the item that superseded them and a downvote count.
    r#"CREATE TABLE failure_signatures (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, signature TEXT NOT NULL,
     kind TEXT NOT NULL CHECK(kind IN ('gate_red','infra','refusal')),
     task_id TEXT NOT NULL, board_id TEXT, tests_json TEXT NOT NULL DEFAULT '[]',
     flaky INTEGER NOT NULL DEFAULT 0, source TEXT, at TEXT NOT NULL,
     UNIQUE(repo_root, signature, task_id));
   CREATE INDEX failure_signatures_task ON failure_signatures(task_id);
   CREATE TABLE failure_resolutions (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, signature TEXT NOT NULL,
     task_id TEXT NOT NULL, commit_sha TEXT NOT NULL, paths_json TEXT NOT NULL,
     blobs_json TEXT NOT NULL DEFAULT '{}', tests_flipped_json TEXT NOT NULL DEFAULT '[]',
     failed_reuse INTEGER NOT NULL DEFAULT 0, at TEXT NOT NULL,
     UNIQUE(repo_root, signature, task_id));
   CREATE TABLE failure_exposures (
     task_id TEXT NOT NULL, repo_root TEXT NOT NULL, signature TEXT NOT NULL,
     at TEXT NOT NULL, PRIMARY KEY(task_id, repo_root, signature));
   ALTER TABLE memory_items ADD COLUMN source TEXT NOT NULL DEFAULT 'agent'
     CHECK (source IN ('agent','failure','cochange','outcome'));
   ALTER TABLE memory_items ADD COLUMN superseded_by TEXT NULL;
   ALTER TABLE memory_items ADD COLUMN downvotes INTEGER NOT NULL DEFAULT 0;"#,
    // v15: `(repo_key, shape)` on `gate_runs`. The gate's `observe()` totals a shape's runs
    // after every contained call; without the index that scan reads the whole table.
    "CREATE INDEX gate_runs_shape ON gate_runs(repo_key, shape);",
    // v16: the hash of a session's prompt prefix, set when the runner spawns it (the board
    // report groups cache reads by it). NULL: the session predates the column.
    "ALTER TABLE run_sessions ADD COLUMN prompt_prefix_hash TEXT;",
    // v17: creator is immutable. A temporary usage handoff changes neither task column.
    r#"ALTER TABLE tasks ADD COLUMN created_by TEXT NOT NULL DEFAULT 'claude' CHECK(created_by IN ('claude','codex'));
    ALTER TABLE tasks ADD COLUMN executor TEXT NOT NULL DEFAULT 'claude' CHECK(executor IN ('claude','codex'));
    ALTER TABLE run_sessions ADD COLUMN executor TEXT NOT NULL DEFAULT 'claude' CHECK(executor IN ('claude','codex'));
    ALTER TABLE run_sessions ADD COLUMN handoff_json TEXT;
    ALTER TABLE task_proposals ADD COLUMN created_by TEXT NOT NULL DEFAULT 'claude' CHECK(created_by IN ('claude','codex'));
    CREATE TABLE usage_pauses (
      id INTEGER PRIMARY KEY AUTOINCREMENT, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
      provider TEXT NOT NULL CHECK(provider IN ('claude','codex')), until_at TEXT NOT NULL,
      reason TEXT NOT NULL CHECK(reason IN ('low_usage','usage_limit','auth')),
      decision TEXT NOT NULL CHECK(decision IN ('pending','accepted','declined','unavailable')));
    CREATE INDEX usage_pauses_board ON usage_pauses(board_id, until_at);"#,
    // v18: who settled a handoff: the person (terminal or `handoff answer`) or their standing
    // `usage.onLimit` policy. NULL while pending and when no switch was possible.
    r#"ALTER TABLE usage_pauses ADD COLUMN decided_by TEXT CHECK(decided_by IN ('user','policy'));"#,
    // v19: detached merge drains use the active board runner's routing policy too.
    "ALTER TABLE runs ADD COLUMN adaptive_route TEXT NOT NULL DEFAULT 'off'
       CHECK(adaptive_route IN ('off','shadow','on'));",
    // v20: `landings`, one row per first-parent commit of the main branch, whoever landed it
    // (`task_outcomes` is keyed by task and belongs to a board). `source = 'backfill'`: read
    // from history by a first capture. A resolution may cite a landing instead of a task.
    // `merge_items.base_sha`: the target's tip the item was gated on, so its landing is known to be
    // `base_sha..gate_sha` even when the runner died before recording it.
    r#"ALTER TABLE merge_items ADD COLUMN base_sha TEXT;
   CREATE TABLE landings (
     repo_root TEXT NOT NULL, sha TEXT NOT NULL, landed_at TEXT NOT NULL,
     subject TEXT NOT NULL DEFAULT '', paths_json TEXT NOT NULL DEFAULT '[]',
     task_id TEXT, board_id TEXT,
     source TEXT NOT NULL CHECK(source IN ('board','direct','backfill')),
     reverted_by TEXT, fixed_by TEXT, recorded_at TEXT NOT NULL,
     PRIMARY KEY(repo_root, sha));
   CREATE INDEX landings_at ON landings(repo_root, landed_at);
   CREATE TABLE failure_resolutions_v20 (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, signature TEXT NOT NULL,
     task_id TEXT, landing_sha TEXT, commit_sha TEXT NOT NULL, paths_json TEXT NOT NULL,
     blobs_json TEXT NOT NULL DEFAULT '{}', tests_flipped_json TEXT NOT NULL DEFAULT '[]',
     failed_reuse INTEGER NOT NULL DEFAULT 0, at TEXT NOT NULL,
     CHECK(task_id IS NOT NULL OR landing_sha IS NOT NULL),
     UNIQUE(repo_root, signature, task_id), UNIQUE(repo_root, signature, landing_sha));
   INSERT INTO failure_resolutions_v20
     (id, repo_root, signature, task_id, commit_sha, paths_json, blobs_json,
      tests_flipped_json, failed_reuse, at)
     SELECT id, repo_root, signature, task_id, commit_sha, paths_json, blobs_json,
      tests_flipped_json, failed_reuse, at FROM failure_resolutions;
   DROP TABLE failure_resolutions;
   ALTER TABLE failure_resolutions_v20 RENAME TO failure_resolutions;"#,
    // v21: `log_entries`, why something was changed, chosen, studied or tuned, what was
    // predicted, and what came of it. Append-only: a settled entry never changes, and settling
    // may only add the outcome. `decisions` rows are listed beside them, never copied.
    // `repo_root` is `other:<hash>` for an entry about thrust made in another repository.
    r#"CREATE TABLE log_entries (
     id TEXT PRIMARY KEY, repo_root TEXT NOT NULL,
     subject TEXT NOT NULL CHECK(subject IN ('repo','thrust')),
     kind TEXT NOT NULL CHECK(kind IN ('change','decision','study','tune')),
     choice TEXT NOT NULL, rejected_json TEXT NOT NULL DEFAULT '[]',
     evidence_json TEXT NOT NULL DEFAULT '[]', board_id TEXT, task_id TEXT,
     metric TEXT, direction TEXT CHECK(direction IN ('at_most','at_least')),
     threshold REAL, check_at TEXT, created_by TEXT NOT NULL, created_at TEXT NOT NULL,
     result REAL, verdict TEXT CHECK(verdict IN ('hit','miss','inconclusive')),
     lesson TEXT, settled_at TEXT,
     CHECK((metric IS NULL) = (check_at IS NULL) AND (metric IS NULL) = (direction IS NULL)
       AND (metric IS NULL) = (threshold IS NULL)),
     CHECK((settled_at IS NULL) = (verdict IS NULL)));
   CREATE INDEX log_entries_repo ON log_entries(repo_root, created_at);
   CREATE INDEX log_entries_open ON log_entries(repo_root) WHERE settled_at IS NULL;
   CREATE TRIGGER log_entries_keep BEFORE DELETE ON log_entries BEGIN
     SELECT RAISE(ABORT, 'log entries are append-only');
   END;
   CREATE TRIGGER log_entries_once BEFORE UPDATE ON log_entries
     WHEN OLD.settled_at IS NOT NULL OR NEW.settled_at IS NULL
       OR (NEW.id, NEW.repo_root, NEW.subject, NEW.kind, NEW.choice, NEW.rejected_json,
           NEW.evidence_json, NEW.board_id, NEW.task_id, NEW.metric, NEW.direction,
           NEW.threshold, NEW.check_at, NEW.created_by, NEW.created_at)
         IS NOT (OLD.id, OLD.repo_root, OLD.subject, OLD.kind, OLD.choice, OLD.rejected_json,
           OLD.evidence_json, OLD.board_id, OLD.task_id, OLD.metric, OLD.direction,
           OLD.threshold, OLD.check_at, OLD.created_by, OLD.created_at)
   BEGIN
     SELECT RAISE(ABORT, 'a log entry only gains its outcome, once');
   END;"#,
    // v22: `thrust loop`. A `loop_boards` row marks a board, and so its tasks, sessions and
    // merge items, as made by the loop. `loop_actions` holds the intent of every action before
    // it is taken and its result after. `loop_filed`: the evidence count a cause was last filed
    // at. Limits and the grant are not here: they live in `~/.thrust/autonomy.json`.
    r#"CREATE TABLE loop_state (
     repo_root TEXT PRIMARY KEY, stopped TEXT, stopped_at TEXT,
     failures INTEGER NOT NULL DEFAULT 0, waiting_json TEXT NOT NULL DEFAULT '[]',
     last_tick_at TEXT);
   CREATE TABLE loop_filed (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, cause_key TEXT NOT NULL,
     count INTEGER NOT NULL, proposal_id TEXT, board_id TEXT, at TEXT NOT NULL);
   CREATE INDEX loop_filed_cause ON loop_filed(repo_root, cause_key);
   CREATE TABLE loop_boards (
     board_id TEXT PRIMARY KEY, repo_root TEXT NOT NULL, cause_key TEXT NOT NULL,
     log_id TEXT NOT NULL, verify TEXT NOT NULL,
     state TEXT NOT NULL DEFAULT 'ready' CHECK(state IN ('ready','running','done','failed')),
     tokens_reserved INTEGER NOT NULL, tokens INTEGER NOT NULL DEFAULT 0,
     paused INTEGER NOT NULL DEFAULT 0, -- by the loop, so a pause of the person stays theirs
     starts INTEGER NOT NULL DEFAULT 0,
     created_at TEXT NOT NULL, started_at TEXT, finished_at TEXT);
   CREATE INDEX loop_boards_repo ON loop_boards(repo_root, created_at);
   CREATE TABLE loop_actions (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, action_json TEXT NOT NULL,
     tokens INTEGER NOT NULL DEFAULT 0, intent_at TEXT NOT NULL, ok INTEGER, result TEXT,
     done_at TEXT);
   CREATE INDEX loop_actions_repo ON loop_actions(repo_root, intent_at);"#,
    // v23: studies. `study_runs` is written as `launching` before the launch command runs, so a
    // crash can never submit the same key twice. `eval_runs`: the scores a study collected, one
    // row per fixture and arm; a promotion the loop makes is computed from them, not from a file.
    r#"CREATE TABLE study_runs (
     repo_root TEXT NOT NULL, run_key TEXT NOT NULL, study TEXT NOT NULL,
     hypothesis TEXT NOT NULL, params_json TEXT NOT NULL, manifest TEXT NOT NULL,
     config TEXT NOT NULL DEFAULT '', series INTEGER NOT NULL, heldout TEXT NOT NULL,
     state TEXT NOT NULL CHECK(state IN
       ('launching','running','done','collected','infra_failed','failed','unknown')),
     attempt INTEGER NOT NULL DEFAULT 1, unknown_checks INTEGER NOT NULL DEFAULT 0,
     job_id TEXT, gpu_hours REAL NOT NULL, prior_gpu_hours REAL NOT NULL DEFAULT 0, log_id TEXT NOT NULL, metrics_json TEXT,
     artifacts_json TEXT, value REAL, next_step TEXT, blocked_by TEXT, launched_at TEXT NOT NULL,
     updated_at TEXT NOT NULL, collected_at TEXT, PRIMARY KEY(repo_root, run_key));
   CREATE INDEX study_runs_study ON study_runs(repo_root, study, launched_at);
   CREATE TABLE eval_runs (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, run_key TEXT NOT NULL,
     param TEXT NOT NULL, candidate_json TEXT NOT NULL, screen INTEGER NOT NULL,
     fixture TEXT NOT NULL, arm TEXT NOT NULL CHECK(arm IN ('baseline','candidate')),
     score REAL NOT NULL, landed INTEGER NOT NULL, tokens INTEGER NOT NULL DEFAULT 0,
     at TEXT NOT NULL, UNIQUE(repo_root, run_key, fixture, arm));
   CREATE INDEX eval_runs_param ON eval_runs(repo_root, param);"#,
    // v24: what every session shows the loop. `session_events` holds the facts the hooks record
    // (never an argument, a message or file content), `session_failures` how each failure of a
    // finished session ended. `unit` is the held task, else `session:<id>`. `ok` is NULL when a
    // chained command ended well: that hides nothing and proves nothing.
    r#"CREATE TABLE session_events (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, session_id TEXT NOT NULL,
     unit TEXT NOT NULL, at TEXT NOT NULL,
     kind TEXT NOT NULL CHECK(kind IN ('command','edit','commit')),
     command TEXT, hash TEXT, ok INTEGER, exit_code INTEGER, ms INTEGER, tests_json TEXT,
     signature TEXT, path TEXT, sha TEXT);
   CREATE INDEX session_events_session ON session_events(repo_root, session_id, id);
   CREATE TABLE session_closed (
     repo_root TEXT NOT NULL, session_id TEXT NOT NULL, upto INTEGER NOT NULL, at TEXT NOT NULL,
     PRIMARY KEY(repo_root, session_id));
   CREATE TABLE session_failures (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, session_id TEXT NOT NULL,
     unit TEXT NOT NULL, signature TEXT NOT NULL, hash TEXT NOT NULL, tests_json TEXT NOT NULL,
     first_at TEXT NOT NULL, at TEXT NOT NULL, minutes REAL NOT NULL,
     state TEXT NOT NULL CHECK(state IN ('failing','fixed')), paths_json TEXT NOT NULL,
     landed_sha TEXT, blobs_json TEXT, UNIQUE(repo_root, session_id, hash, first_at));
   CREATE INDEX session_failures_signature ON session_failures(repo_root, signature);
   CREATE INDEX session_failures_unit ON session_failures(unit);
   CREATE TABLE session_exposures (
     repo_root TEXT NOT NULL, signature TEXT NOT NULL, unit TEXT NOT NULL,
     session_id TEXT NOT NULL, at TEXT NOT NULL,
     PRIMARY KEY(repo_root, signature, session_id));
   CREATE TABLE loop_push (
     repo_root TEXT PRIMARY KEY, target TEXT NOT NULL, sha TEXT NOT NULL, error TEXT,
     at TEXT NOT NULL);
   CREATE TABLE explorations (
     id TEXT PRIMARY KEY, repo_root TEXT NOT NULL, goal TEXT NOT NULL, goal_hash TEXT NOT NULL,
     goal_json TEXT NOT NULL, aim TEXT NOT NULL DEFAULT '', start_commit TEXT NOT NULL,
     started_by TEXT NOT NULL CHECK(started_by IN ('user', 'loop')),
     state TEXT NOT NULL CHECK(state IN ('running', 'won', 'filed', 'none', 'stopped')),
     base_json TEXT, stop_asked INTEGER NOT NULL DEFAULT 0, log_id TEXT,
     best_variant INTEGER, best_step INTEGER, best_score REAL, confirmed INTEGER,
     result TEXT, board_id TEXT, created_at TEXT NOT NULL, finished_at TEXT);
   CREATE INDEX explorations_repo ON explorations(repo_root, created_at);
   -- Tokens no step holds: planner calls and steps that were started over.
   CREATE TABLE explore_spend (
     exploration_id TEXT NOT NULL, tokens INTEGER NOT NULL, at TEXT NOT NULL);
   CREATE INDEX explore_spend_exploration ON explore_spend(exploration_id);
   CREATE TABLE explore_variants (
     exploration_id TEXT NOT NULL, variant INTEGER NOT NULL, route TEXT NOT NULL,
     first_plan TEXT NOT NULL DEFAULT '', state TEXT NOT NULL CHECK(state IN ('open', 'ended')),
     why TEXT, PRIMARY KEY(exploration_id, variant));
   CREATE TABLE explore_steps (
     exploration_id TEXT NOT NULL, variant INTEGER NOT NULL, step INTEGER NOT NULL,
     session_id TEXT NOT NULL UNIQUE, route TEXT NOT NULL, plan TEXT NOT NULL, expect_json TEXT,
     state TEXT NOT NULL CHECK(state IN ('running', 'worked', 'done', 'broken')),
     commit_sha TEXT, score REAL, met INTEGER, note TEXT NOT NULL DEFAULT '', next_json TEXT,
     tokens INTEGER NOT NULL DEFAULT 0, minutes REAL NOT NULL DEFAULT 0, why TEXT,
     worktree TEXT NOT NULL, started_at TEXT NOT NULL, done_at TEXT,
     PRIMARY KEY(exploration_id, variant, step));
   CREATE TABLE goal_scores (
     repo_root TEXT NOT NULL, goal TEXT NOT NULL, goal_hash TEXT NOT NULL,
     commit_sha TEXT NOT NULL, scores_json TEXT NOT NULL, at TEXT NOT NULL,
     PRIMARY KEY(repo_root, goal, goal_hash, commit_sha));
   -- The code variant a study run ran; empty for the approved code.
   ALTER TABLE study_runs ADD COLUMN commit_sha TEXT NOT NULL DEFAULT '';"#,
    // v25: unattended boards. `request_goals`: what the person's request asks for, never deleted
    // or reworded. `hold_reviews`: a verdict counts for one task, one kind of hold and one exact
    // change (`identity`). `controller_calls` is written as `started` before the model is asked,
    // so a killed run repeats a call once. `imported_failures`: failures of finished study boards
    // in other databases; the UNIQUE makes a second import add nothing.
    r#"CREATE TABLE request_goals (
     board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE, goal TEXT NOT NULL,
     parent TEXT, quote TEXT NOT NULL, title TEXT NOT NULL, check_json TEXT NOT NULL,
     status TEXT NOT NULL DEFAULT 'open' CHECK(status IN ('open','partly','met','parked')),
     missing TEXT, waiting_for TEXT, commit_sha TEXT, attempts INTEGER NOT NULL DEFAULT 0,
     created_at TEXT NOT NULL, updated_at TEXT NOT NULL, reviewed_at TEXT,
     PRIMARY KEY(board_id, goal));
   CREATE TABLE findings (
     id INTEGER PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     problem TEXT NOT NULL, paths_json TEXT NOT NULL, evidence TEXT NOT NULL, patch TEXT,
     blocking INTEGER NOT NULL DEFAULT 0, reporters_json TEXT NOT NULL,
     state TEXT NOT NULL CHECK(state IN
       ('open','planner','attached','leaf','taken','declined','deferred')),
     owner_task TEXT, leaf_task TEXT, reason TEXT, created_at TEXT NOT NULL,
     updated_at TEXT NOT NULL);
   CREATE INDEX findings_board ON findings(board_id, state);
   CREATE INDEX findings_owner ON findings(owner_task);
   CREATE TABLE hold_reviews (
     id INTEGER PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     task_id TEXT NOT NULL, kind TEXT NOT NULL, identity TEXT NOT NULL,
     verdict TEXT NOT NULL CHECK(verdict IN ('merge','fix','planner')), reason TEXT NOT NULL,
     cost_usd REAL, at TEXT NOT NULL);
   CREATE INDEX hold_reviews_change ON hold_reviews(task_id, kind, identity);
   CREATE TABLE controller_calls (
     id INTEGER PRIMARY KEY, board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
     run_id TEXT NOT NULL, kind TEXT NOT NULL, input_json TEXT NOT NULL,
     state TEXT NOT NULL CHECK(state IN ('started','answered','applied','failed')),
     attempt INTEGER NOT NULL DEFAULT 1, reply_json TEXT, error TEXT, cost_usd REAL,
     tokens INTEGER NOT NULL DEFAULT 0, started_at TEXT NOT NULL, ended_at TEXT);
   CREATE INDEX controller_calls_board ON controller_calls(board_id, id);
   CREATE TABLE imported_failures (
     id INTEGER PRIMARY KEY, repo_root TEXT NOT NULL, board_id TEXT NOT NULL,
     task_key TEXT NOT NULL, kind TEXT NOT NULL, signature TEXT NOT NULL, detail TEXT NOT NULL,
     at TEXT NOT NULL, UNIQUE(repo_root, board_id, task_key, kind, signature));
   ALTER TABLE merge_items ADD COLUMN hold_kind TEXT;"#,
];

/// The schema version this binary writes.
pub const SCHEMA_VERSION: i64 = MIGRATIONS.len() as i64;
