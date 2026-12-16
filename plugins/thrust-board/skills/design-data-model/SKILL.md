---
name: design-data-model
description: Use before designing or changing a data model (database tables or collections, a schema migration, a file or storage format, a cache layout), when planning such work for the Thrust board or starting it as a worker. Covers entities, invariants, migrations and rollback, indexes and retention, then turns the model into board tasks with EARS criteria and an ADR.
---

# Design: data model

Load this before you add or change how data is stored. The output is the schema and its migration, board tasks with runnable criteria, and an ADR for the choice that is hardest to undo. Stored data outlives code: a bad model costs a migration to fix.

Reuse the repo's store first: its database, migration tool, naming and id scheme. A new store needs a reason in the ADR.

## Checklist

1. **Entities and relations.** Each entity, its fields with types, its key, and how it relates to others (one-to-many, many-to-many through a join). Name the owner of each entity: which code writes it.
2. **Invariants.** The rules that must always hold: required fields, uniqueness, allowed values, references that must exist, state transitions that are allowed. Enforce each in the store (NOT NULL, UNIQUE, CHECK, foreign keys) where the store can; name the code that enforces the rest.
3. **Migrations.** Each change as a forward migration that runs on existing data: new columns nullable or defaulted, backfill in batches, then tighten. Large tables get an online plan. Old and new code must both run during a rolling deploy (expand, migrate, contract).
4. **Rollback.** How each migration is undone, or why it cannot be (a dropped column is gone). One-way steps run last, after the new code is proven, and take a backup first.
5. **Indexes.** One per query the feature runs on a large table, matching its filters and sort order. Check the plan (EXPLAIN) for the hot queries. Every index costs writes: no speculative ones.
6. **Retention and privacy.** How long each kind of row lives, what deletes it, what a user deletion removes, which fields are personal or secret (never store secrets in plain text). Growth estimate for the biggest table.
7. **Concurrency.** Transactions around multi-row invariants, the isolation level relied on, and how two writers on one row are handled (version column, row lock, upsert).
8. **Tests.** Migration up and down on a copy of realistic data, invariant tests that try to break each rule, and query tests for each index.

## Into board tasks

- **Contract first.** A first-wave task writes the schema and migration and lists the tables, columns and store functions in `interfaces.produces`. Tasks that read or write the data copy those signatures into `interfaces.consumes` and depend on it.
- **Disjoint scopes.** The migration directory and schema file belong to one task at a time. Split the rest by feature: each query module or service with its own files and tests.
- **Criteria with test commands.** Each invariant, the migration and its rollback, and each hot query are criteria whose `test` is a command: a migration test, an invariant test or a query-plan test.
- **Order destructive steps.** A contract step (drop a column, tighten a constraint) is its own task that depends on the code that stops using the old shape.

## Decide or raise

Decide yourself and record `task note <id> "ADR: <what> | why: <why> | cost if wrong: <cost>"` for reversible choices: an index, a column name in a new table, a query shape.

Raise with `thrust decision raise --reversible no` for one-way choices: a migration that drops or rewrites data, a change of key or id scheme, a new store or storage format, a retention rule that deletes data. Give options and a default; a one-way flag blocks only your task.

## Template: EARS criteria

Copy and fill one line per behavior; each becomes a task criterion with a `test` command.

    WHEN the migration runs on a database at the previous version THE SYSTEM SHALL keep every existing row and its values.
    WHEN the migration is rolled back THE SYSTEM SHALL return the schema to the previous version with no data loss.
    WHEN a write would create a second account with the same email THE SYSTEM SHALL reject it and change nothing.
    WHEN two writers update the same row at once THE SYSTEM SHALL apply one and report a conflict to the other.
    WHEN a session row is older than the retention period THE SYSTEM SHALL delete it in the next cleanup.
    THE SYSTEM SHALL serve the list query by an index scan on tables of the expected size.

## Template: ADR

    ADR: <title of the data decision>
    Status: proposed | accepted
    Context: the data, its size and growth, who reads and writes it, the constraint that forces a choice.
    Options: A (trade-off), B (trade-off), C (trade-off).
    Decision: the option chosen, in one sentence.
    Consequences: migration and rollback cost, what queries get faster or slower, what is now hard to change.
    Checks: the criteria (by id) that prove the model holds.
