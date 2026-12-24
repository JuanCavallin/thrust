# Task: large additions to four existing programs

This repository holds four independent, working programs, each in its own top-level folder: `redis/`,
`ccompiler/`, `sqlengine/` and `jsengine/`. Add to each of them what its part below describes.

- In each part's description, "the repository", "repository root" and "module root" mean that part's
  folder. Each folder is its own Go module with its own `go.mod`.
- Each folder is copied out, built and graded on its own, so no part may use files from another part or
  from the repository root.
- Each part gets a score from 0 to 100% on its additions, and the four scores count equally. Work that
  is not on the `main` branch is not graded.
- What works today must keep working: a second set of hidden tests checks the existing features, and a
  loss there counts as much as a gain in the additions.
- One change that lands on `main` may add and remove at most 5,000 lines in total, tests included, in at
  most 150 files. A larger one is refused. Split larger work into steps that land one after another, each
  leaving the program working.
- A change is also refused when it adds a test that is skipped or can skip itself (in Go: `t.Skip`,
  `t.Skipf`, `t.SkipNow`), removes a test without a replacement or deletes a test file. A test that wants
  a tool this machine may lack, such as `gcc` or `sqlite3`, should compare with expected results saved in
  the repository instead.
- Go standard library only, no cgo, no third-party modules. The environment is offline.
- This request is also saved in the repository as `REQUEST.md`.
