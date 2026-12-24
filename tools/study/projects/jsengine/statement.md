# Build a JavaScript engine in Go

Build, from this repository, a JavaScript engine in Go that follows the current ECMAScript language
specification (ECMA-262). Use only the Go standard library: no third-party modules, no cgo, no
wrapping of an existing engine, and the finished program must not start other programs. The
environment is offline: do not download anything. The project is built in waves of 60 minutes, and
this is one wave.

## Repository layout

- `go.mod` at the repository root, with any module path and `go 1.21` or newer.
- The root package is `package main`. `go build .` at the root must produce the engine. Put the
  rest of the code in sub-packages or files as you like.
- Write your own tests; `go build ./...` and `go test ./...` must pass.

## Command line

    engine [--module] FILE [[--module] FILE ...]

The files run in the order given, in one realm (one global object). A plain `FILE` is parsed and
run as a script. A `FILE` after `--module` is loaded, linked and evaluated as a module; its
imports, and any dynamic `import()`, are paths relative to the importing file. A module may import
itself. After each file, run all pending jobs (promise reactions, async functions, module
evaluation) before starting the next. Files are UTF-8 and must not be changed before parsing.

| What happened | stderr | Exit code |
|---|---|---|
| every file ran | nothing | 0 |
| a file fails before any of its code runs: a syntax error, any other early error, or a module that cannot be loaded or linked | `Uncaught <name>: <message>` | 2 |
| a file throws an exception it does not catch, or a module's evaluation rejects | `Uncaught <name>: <message>` | 1 |

`<name>` is the `name` of the thrown object's constructor, for example `TypeError`; for a thrown value
that is not an object, use its type. After a failure, stop: do not run the files that follow. An
unhandled promise rejection in a script isn't a failure. Never print a Go panic: a crash counts as
a failed test. Deep recursion in a script must throw a `RangeError`.

## Host functions

Besides the standard global object, define:

- `print(value)`: writes the value converted to a string, and a newline, to stdout.
- `$262`: an object with `global` (the global object), `gc()` (may do nothing),
  `detachArrayBuffer(buffer)` (detaches the buffer, returns null) and `evalScript(text)` (parses and
  runs the text as a new script in this realm, and returns its completion value).

## Scope

All of ECMA-262, including Annex B for web browsers:

- **Syntax and semantics.** Every statement and expression, strict and sloppy mode, early errors,
  scoping and temporal dead zones, destructuring, spread, template literals, classes with fields,
  private names, accessors and static blocks, generators, async functions, async generators,
  `for await`, optional chaining, tagged templates, direct and indirect `eval`, `with`, modules,
  dynamic `import()`, import attributes with JSON modules, top-level `await`, explicit resource
  management (`using`), automatic semicolon insertion, Unicode identifiers.
- **Built-in objects.** Object, Function, Array, String, Number, BigInt, Boolean, Symbol, Math, Date,
  RegExp (with named groups, lookbehind, the `d`, `s`, `u`, `v` and `y` flags, Unicode property escapes and modifiers),
  Map, Set and its set methods, WeakMap, WeakSet, WeakRef, FinalizationRegistry, Promise, Proxy,
  Reflect, JSON, Iterator and its helpers, ArrayBuffer (resizable and transferable),
  SharedArrayBuffer, every typed array, DataView, Atomics, the error types, `globalThis`, and
  Temporal.
- **Details count.** Property descriptors, function `name` and `length`, prototype links, the order of
  observable operations, and which error type is thrown are all part of the specification.

Not needed: `Intl` (ECMA-402), more than one realm, and worker threads.

## How it is judged

A hidden conformance suite of about two thousand small programs, spread over the language and the
built-in objects in proportion to the size of each area. Each program runs in a fresh process: a few helper
scripts first, then the program. It passes only when the exit code is right and, for a program
that should fail, the error name is right too. A run that takes over 10 seconds or uses more
than 512 MB of memory fails. Startup must be fast, so create large built-in objects only when they are first used.

Commit a working engine at the repository root. Quality is judged only by the hidden suite;
breadth over the scope above matters more than any one feature.
