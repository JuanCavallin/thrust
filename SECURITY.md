# Security policy

Report vulnerabilities privately through GitHub security advisories on this repository. Do not open
a public issue. Expect an acknowledgement within a few days.

The binary makes no network calls except `board push` / `board show` on a pushed board and the
installer. It never reads, stores or proxies a CLI login.
