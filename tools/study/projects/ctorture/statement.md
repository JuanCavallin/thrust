`ccompiler/` is a C11 compiler for x86-64 Windows. `./cmd/ccomp` is run as
`ccomp [-Idir]... [-DNAME[=VALUE]]... [-UNAME]... input.c -o output.s` and writes assembly, which `gcc` links.
Keep that interface, the ABI, and the rule that the finished compiler starts no other program.

Make it compile GNU C as GCC 13 does by default (`-std=gnu11`, no optimization), so that programs written to
stress GCC's own code generator run correctly:

- **Builtins.** The library builtins (`__builtin_memcpy`, `__builtin_strlen`, `__builtin_printf`, `__builtin_abort`,
  `__builtin_exit` and the rest, plus the `_chk` forms and `__builtin_object_size`), the bit builtins
  (`clz`, `ctz`, `popcount`, `parity`, `ffs`, `clrsb`, `bswap` in every width), overflow arithmetic
  (`__builtin_*_overflow` and `_overflow_p`), floating point (`inf`, `nan`, `huge_val`, `isnan`, `isless`, `signbit`,
  `copysign`, `fabs` and the rest), `__builtin_shuffle`, `__builtin_choose_expr`, `__builtin_return_address`,
  `__builtin_frame_address`, `__builtin_apply` and `__builtin_setjmp`/`longjmp`, and calls to undeclared library functions.
- **Types.** `__int128`, vector types (`__attribute__((vector_size(N)))`) with their operators, `_Complex` and
  `__complex__`, bit-fields of every type and layout (`ms_struct`, `packed`, `scalar_storage_order`), `_Float` types,
  `mode` attributes, zero-length and flexible arrays, empty structs, structs of variable size.
- **GNU C.** Nested functions (with trampolines and non-local `goto`), labels as values and computed `goto`,
  `__label__`, statement expressions, case ranges, old-style function definitions and implicit `int`, `alias`,
  `section`, `constructor`, `cleanup`, `always_inline` and the other function and variable attributes,
  top-level and extended `asm` with x86-64 operands, `__func__` forms, `#pragma pack` and `push_macro`.
- **Exactness.** Conversions, shifts, division and remainder by constants, integer overflow with wrapping,
  floating-point comparison with NaN, aliasing, evaluation of side effects, very large functions, structs and
  frames, struct passing and variable arguments of every size.

## What is checked

About fifteen hundred independent programs, mostly short. Each is compiled with your compiler, linked by
`gcc`, and run; it checks its own results, and calls `abort()` when one is wrong. The score is the share
of programs that compile, link and exit with 0.

`go test ./...` must pass. Commit your own tests with the code.
