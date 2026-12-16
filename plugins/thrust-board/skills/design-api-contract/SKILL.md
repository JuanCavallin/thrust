---
name: design-api-contract
description: Use before designing or changing an API contract (HTTP or RPC endpoints, a library's public interface, events or messages between services), when planning such work for the Thrust board or starting it as a worker. Covers resources, errors, versioning, idempotency, pagination and compatibility tests, then turns the contract into board tasks with EARS criteria and an ADR.
---

# Design: API contract

Load this before you fix the shape of an interface other code or other people call. The output is the contract itself (types, routes, schemas), board tasks with runnable criteria, and an ADR for the choice that is hardest to undo. A published contract is a one-way door: design it before the code.

Reuse the repo's conventions first: its existing routes, error format, auth, serialization and schema files. Match them unless the ADR says why not.

## Checklist

1. **Resources and operations.** Name each resource and its operations, with request and response shapes and field types. Mark each field required or optional, and its units and formats (times in UTC ISO 8601, ids as strings).
2. **Errors.** One error shape for the whole API: a stable machine code, a human message and the field at fault. List each operation's error codes and status codes (400 bad input, 401/403 auth, 404, 409 conflict, 422, 429, 5xx). Never leak stack traces or internal ids.
3. **Versioning and compatibility.** How the contract evolves: additive changes only within a version, unknown fields ignored by readers, how a breaking change ships (new version, deprecation window, a header or path). Write down what counts as breaking.
4. **Idempotency.** Which writes are safe to retry. Creates take a client idempotency key or a natural key; retries return the first result. Say what a timeout means to the caller.
5. **Pagination and limits.** Lists paginate from day one (cursor over offset for changing data), with a default and a maximum page size, a stable order and a documented filter and sort set. Rate limits and payload size limits named.
6. **Auth and security.** Who may call each operation, what is checked, what is logged. Input validated at the edge.
7. **Concurrency.** How lost updates are prevented (ETag or version field with 409 on mismatch) where two writers can race.
8. **Compatibility tests.** Plan contract tests: a schema or snapshot of every request and response, an old-client test against the new server for each change, and error-shape tests.

## Into board tasks

- **Contract first.** A first-wave task writes the schema, types or route signatures and lists them exactly in `interfaces.produces`. Server, client and docs tasks copy them verbatim into `interfaces.consumes` and depend on it. Nobody changes the contract outside that task.
- **Disjoint scopes.** Split by resource or by side (server handlers, client, docs), each with its own files. The shared schema file belongs to the contract task only.
- **Criteria with test commands.** Each operation's success, each error code and each compatibility promise is a criterion whose `test` is a command: a contract test, a schema check or an integration test against the real handler.
- **One small endpoint stays one task.**

## Decide or raise

Decide yourself and record `task note <id> "ADR: <what> | why: <why> | cost if wrong: <cost>"` for internal choices that callers cannot see: handler structure, internal naming, which library parses the body.

Raise with `thrust decision raise --reversible no` for anything callers see once it ships: a new public endpoint or field name, the error format, the versioning scheme, the auth model, removing or renaming anything. Give options and a default; a one-way flag blocks only your task.

## Template: EARS criteria

Copy and fill one line per behavior; each becomes a task criterion with a `test` command.

    WHEN a client creates an order with an idempotency key already used THE SYSTEM SHALL return the first result and create nothing.
    WHEN a request fails validation THE SYSTEM SHALL return 400 with the error code and the field at fault.
    WHEN a list request omits the page size THE SYSTEM SHALL return at most the default page and a next cursor.
    WHEN an update carries a stale version THE SYSTEM SHALL return 409 and change nothing.
    WHEN a v1 client sends a request to the new server THE SYSTEM SHALL answer it as v1 did.
    THE SYSTEM SHALL ignore unknown fields in requests.

## Template: ADR

    ADR: <title of the contract decision>
    Status: proposed | accepted
    Context: who calls the interface, what must stay compatible, the constraint that forces a choice.
    Options: A (trade-off), B (trade-off), C (trade-off).
    Decision: the option chosen, in one sentence.
    Consequences: what callers must do, what changes become breaking, the migration path.
    Checks: the criteria (by id) that prove the contract holds.
