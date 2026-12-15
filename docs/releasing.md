# Releasing

release-please tags `vX.Y.Z`; `.github/workflows/release.yml` (hand-maintained) then builds
six targets, checks each binary is under 6 MB, builds per-target `.mcpb` bundles, writes
`SHA256SUMS`, and uploads everything to a draft release that it publishes last.

- `server.json` in the repo is a template with placeholder hashes. The workflow rewrites the
  version, URLs and `file_sha256` values from `SHA256SUMS` into a `server.json` release asset and
  fails if any placeholder remains. Submitting that file to the MCP Registry is owner-gated.
- The `.mcpb` manifest shape (binary server, `thrust mcp`) follows the MCPB 0.2 spec and has not
  been validated against a real registry submission.
- Tags pushed with `GITHUB_TOKEN` do not trigger `release.yml`; use a PAT in release-please or
  run the workflow by hand with the tag.
- `release-smoke.yml` takes a tag (for example `v0.2.1-rc.1`); `macos-15-intel` is the assumed
  Intel macOS runner label.
