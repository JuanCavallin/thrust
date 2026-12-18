# tabular

Reads, checks, transforms and writes small tables in four text formats (csv, tsv, jsonl, kv).
Formats and ops live in registries (`tabular.registry`) that plugins extend; every error is a
`tabular.errors.TabularError`. `tabular.core` keeps the old (result, error) API.
Run the tests with `python -m pytest -q`.
