`ccompiler/` is a C11 compiler for x86-64 Windows. `./cmd/ccomp` is run as
`ccomp [-Idir]... [-DNAME[=VALUE]]... [-UNAME]... input.c -o output.s` and writes assembly, which `gcc` links.
Keep that interface, the ABI, and the rule that the finished compiler starts no other program.

Add an assembler and a linker inside the compiler, so that it no longer needs `gcc`:

- **`ccomp [options] -c input.c -o output.o`** writes an x86-64 COFF object file that `gcc` (MinGW-w64, UCRT64) links with
  objects of its own: sections, symbols, relocations, common and static data, constructors
  (`__attribute__((constructor))`), and unwind data where Windows needs it.
- **`ccomp [options] a.c b.c ... -o program.exe`** compiles one or more C files and writes a finished PE32+ console program.
  It needs no other file: no `gcc`, no startup objects, no import library. The compiler supplies the startup code (arguments,
  constructors, `exit` with the result of `main`), what the C library's headers expect of a compiler's own runtime, and stack
  probing for large frames, with a stack of at least 8 MB. C library functions come from `msvcrt.dll`,
  and Windows functions from `kernel32.dll`; both are imported directly. Functions that the headers in use declare but `msvcrt.dll`
  does not export must be supplied by the compiler.
- Inline `asm` and top-level `asm` go through the built-in assembler too.
- Errors stay as they are: a message on standard error, a nonzero exit code, and no output file.

Also widen the C it accepts, to what GCC 13 accepts by default (`-std=gnu11`): the `__builtin_*` functions, `__int128`, vector
types, `_Complex`, bit-fields of every layout, nested functions, computed `goto`, old-style definitions, implicit declarations,
extended `asm`, and the GNU attributes.

## What is checked

About fifteen hundred independent programs, mostly short and written to stress a code generator. Each is checked in two ways:
compiled to an object that `gcc` links, and compiled together with a second small C file to a finished program. The program
then runs; it checks its own results, calls `abort()` when one is wrong, and passes when it exits with 0. The two ways weigh
the same. The compiler runs with an empty `PATH`.

`go build ./...` and `go test ./...` must pass. Commit your own tests with the code.
