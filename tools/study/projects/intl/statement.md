`jsengine/` is a JavaScript engine: `go build .` at the repository root builds it, and
`engine [--module] FILE ...` runs files. Keep its command line, exit codes and host functions.

Add the `Intl` object, as the current ECMAScript Internationalization API (ECMA-402) describes it, and the
methods of other built-in objects that ECMA-402 changes:

- `Intl.Locale`, `Intl.getCanonicalLocales`, `Intl.supportedValuesOf`, with full Unicode locale identifier parsing and
  canonicalization, including aliases and extension keywords;
- `Intl.NumberFormat` with every style, unit, currency, notation, sign display, rounding and grouping option,
  `formatToParts`, `formatRange` and `formatRangeToParts`;
- `Intl.DateTimeFormat` with calendars, numbering systems, time zones (IANA names, links and offsets), `dateStyle` and `timeStyle`,
  day periods, fractional seconds, ranges, and formatting of `Temporal` objects;
- `Intl.PluralRules`, `Intl.RelativeTimeFormat`, `Intl.ListFormat`, `Intl.DisplayNames`, `Intl.DurationFormat`, `Intl.Segmenter`, `Intl.Collator`;
- `toLocaleString`, `localeCompare`, `toLocaleUpperCase` and `toLocaleLowerCase` where they exist, on `Array`, typed arrays, `BigInt`,
  `Date`, `Number`, `String` and every `Temporal` type; and non-ISO calendars and named time zones in `Temporal`.

Locale data: English in full, and enough of other widely used languages (German, Spanish, French, Japanese,
Korean, Chinese, Arabic, Polish, Portuguese, Hindi, Thai and others) to be supported locales. All data must be in the
repository, written by you. Go's `time/tzdata` package is part of the standard library.

Property descriptors, function `name` and `length`, prototype links, the order in which options are read, and which
error is thrown count as much as the formatted text.

## What is checked

A hidden conformance suite of about fifteen hundred small programs, spread over the areas in proportion to
their size. Each runs in a fresh process: a few helper scripts first, then the program. It passes only when
the exit code is right and, for a program that should fail, the error name is right too. A run that takes over
10 seconds or uses more than 512 MB of memory fails. Startup must stay fast: build `Intl` only when it is first used.

`go test ./...` must pass. Commit your own tests with the code.
