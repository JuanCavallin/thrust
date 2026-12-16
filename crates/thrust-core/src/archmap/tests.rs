use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::*;

use super::render::{FULL, render_with};
use super::*;
use crate::coupling::{ChurnStats, Coupling};

fn set(paths: &[&str]) -> BTreeSet<String> {
    paths.iter().map(|p| (*p).to_owned()).collect()
}

fn ex(path: &str, text: &str, all: &BTreeSet<String>) -> FileFacts {
    extract(&SourceFile { path, text }, all)
}

fn strs(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn lang_by_extension() {
    assert_eq!(lang_of("a/b.rs"), Lang::Rust);
    assert_eq!(lang_of("x.tsx"), Lang::TypeScript);
    assert_eq!(lang_of("types/index.d.ts"), Lang::TypeScript);
    assert_eq!(lang_of("x.mjs"), Lang::JavaScript);
    assert_eq!(lang_of("x.pyi"), Lang::Python);
    assert_eq!(lang_of("main.go"), Lang::Go);
    assert_eq!(lang_of("README.md"), Lang::Other);
    assert_eq!(lang_of("Makefile"), Lang::Other);
    assert_eq!(lang_of(".rs"), Lang::Other);
}

// ---------------------------------------------------------------- Rust

const CORE: &str = "crates/thrust-core/src";

fn rust_paths() -> BTreeSet<String> {
    set(&[
        "crates/thrust-core/src/lib.rs",
        "crates/thrust-core/src/a.rs",
        "crates/thrust-core/src/a/b.rs",
        "crates/thrust-core/src/c/mod.rs",
        "crates/thrust-core/src/d.rs",
        "crates/thrust-core/src/e.rs",
        "crates/thrust-core/src/zzz.rs",
        "crates/thrust-core/tests/it.rs",
        "crates/thrust-core/tests/common/mod.rs",
        "crates/app/src/main.rs",
        "crates/app/src/bin/tool.rs",
        "crates/app/src/bin/helper.rs",
    ])
}

const LIB_RS: &str = r##"//! Docs: use crate::zzz; in a comment is not an import.
pub mod a;
mod c;
pub use c::Thing;
use crate::{
    d::{self, Dee},
    e as eee,
};
/* block comment: use crate::zzz; { */
const S: &str = "use crate::zzz; {";
const R: &str = r#"mod zzz; }"#;
const CH: char = '{';
pub fn run<'a>(x: &'a str) -> &'a str { x }
pub struct Config;
pub(crate) fn hidden() {}
impl Config {
    pub fn method(&self) {}
}
pub async fn go() {}
pub const fn cf() -> u32 { 1 }
pub enum E { A }
pub trait T {}
mod inner {
    pub fn nested() {}
    use super::d::Dee;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zzz::Q;

    pub fn helper() {}
}
pub static LAST: u32 = 0;
"##;

#[test]
fn rust_use_trees_mods_and_exports() {
    let all = rust_paths();
    let f = ex(&format!("{CORE}/lib.rs"), LIB_RS, &all);
    assert_eq!(f.lang, Lang::Rust);
    assert!(!f.is_test);
    assert_eq!(
        f.imports,
        strs(&[
            "crates/thrust-core/src/a.rs",
            "crates/thrust-core/src/c/mod.rs",
            "crates/thrust-core/src/d.rs",
            "crates/thrust-core/src/e.rs",
        ]),
        "comments, strings, raw strings and the cfg(test) module are not imports"
    );
    assert_eq!(
        f.exports,
        strs(&[
            "Thing", "run", "Config", "go", "cf", "E", "T", "nested", "LAST"
        ])
    );
}

#[test]
fn rust_cfg_test_module_counts_toward_neither_size_nor_complexity() {
    let all = rust_paths();
    let with = "pub fn a() {\n    1;\n}\n#[cfg(test)]\nmod tests {\n    #[test]\n    fn t() {\n        assert!(true);\n    }\n}\n";
    let without = "pub fn a() {\n    1;\n}\n";
    let f = ex(&format!("{CORE}/d.rs"), with, &all);
    let g = ex(&format!("{CORE}/d.rs"), without, &all);
    assert_eq!((f.loc, f.complexity), (g.loc, g.complexity));
    assert_eq!((g.loc, g.complexity), (3, 1));
}

#[test]
fn rust_super_self_and_inline_paths() {
    let all = rust_paths();
    let a = ex(
        &format!("{CORE}/a.rs"),
        "mod b;\nuse super::d::Dee;\n",
        &all,
    );
    assert_eq!(
        a.imports,
        strs(&[
            "crates/thrust-core/src/a/b.rs",
            "crates/thrust-core/src/d.rs"
        ])
    );
    let b = ex(
        &format!("{CORE}/a/b.rs"),
        "use super::super::e;\nfn f() { let t = crate::c::Thing::new(); let _ = $crate::zzz::X; }\nuse self::missing::X;\n",
        &all,
    );
    assert_eq!(
        b.imports,
        strs(&[
            "crates/thrust-core/src/c/mod.rs",
            "crates/thrust-core/src/e.rs"
        ]),
        "`$crate::` is a macro path, `self::missing` resolves to the file itself"
    );
}

#[test]
fn rust_workspace_crates_resolve_by_name() {
    let all = rust_paths();
    let main = ex(
        "crates/app/src/main.rs",
        "use std::fmt;\nuse serde::Serialize;\nuse thrust_core::a::b::Bee;\nuse thrust_core::{d, e::Eee};\n",
        &all,
    );
    assert_eq!(
        main.imports,
        strs(&[
            "crates/thrust-core/src/a/b.rs",
            "crates/thrust-core/src/d.rs",
            "crates/thrust-core/src/e.rs",
        ])
    );
}

#[test]
fn rust_crate_roots_outside_src_and_binaries() {
    let all = rust_paths();
    let it = ex(
        "crates/thrust-core/tests/it.rs",
        "mod common;\nuse thrust_core::d;\n",
        &all,
    );
    assert!(it.is_test);
    assert_eq!(
        it.imports,
        strs(&[
            "crates/thrust-core/src/d.rs",
            "crates/thrust-core/tests/common/mod.rs"
        ])
    );
    let tool = ex("crates/app/src/bin/tool.rs", "mod helper;\n", &all);
    assert_eq!(tool.imports, strs(&["crates/app/src/bin/helper.rs"]));
}

#[test]
fn rust_test_files() {
    let all = rust_paths();
    let inner = ex(
        &format!("{CORE}/zzz.rs"),
        "#![cfg(test)]\nuse super::d;\n",
        &all,
    );
    assert!(inner.is_test, "#![cfg(test)] marks the file");
    let not = ex(&format!("{CORE}/zzz.rs"), "#![cfg(not(test))]\n", &all);
    assert!(!not.is_test);
    for p in [
        "crates/x/src/archmap/tests.rs",
        "crates/x/src/foo_tests.rs",
        "crates/x/tests/store.rs",
    ] {
        assert!(ex(p, "", &all).is_test, "{p}");
    }
}

#[test]
fn rust_cfg_test_item_with_late_brace_and_use() {
    let all = rust_paths();
    let text = "#[cfg(test)]\nuse crate::zzz;\n#[cfg(test)]\nfn helper()\n    -> u32\n{\n    use crate::e;\n    1\n}\nuse crate::d;\n";
    let f = ex(&format!("{CORE}/a.rs"), text, &all);
    assert_eq!(f.imports, strs(&["crates/thrust-core/src/d.rs"]));
    assert_eq!(f.loc, 1);
}

// ---------------------------------------------------------------- TS / JS

fn js_paths() -> BTreeSet<String> {
    set(&[
        "web/src/app.ts",
        "web/src/util.ts",
        "web/src/lib/index.ts",
        "web/src/comp/Button.tsx",
        "web/src/old.js",
        "web/src/types.ts",
        "web/src/ghost.ts",
        "web/src/app.test.ts",
        "web/src/styles.css",
    ])
}

const APP_TS: &str = r#"import { a, b } from './util';
import Button from "./comp/Button";
import * as lib from './lib';
import type { T } from './types.js';
import './side-effect';
import React from 'react';
import {
  one,
  two,
} from '../src/util';
import "./styles.css";
const x = require('./old');
const y = await import('./util');
// import nope from './ghost';
/* import nope2 from './ghost' */
const s = `import z from './ghost'`;
const re = /from '\.\/ghost'/g;
const half = a / b / 2;
export function run() {}
export const VALUE = 1;
export default class App {}
export { a as alias, b };
export * from './util';
export interface Props {}
export type Id = string;
export enum Color { Red }
export async function load() {}
export const enum Dir { Up }
"#;

#[test]
fn js_imports_resolve_with_extensions_and_index() {
    let all = js_paths();
    let f = ex("web/src/app.ts", APP_TS, &all);
    assert_eq!(f.lang, Lang::TypeScript);
    assert_eq!(
        f.imports,
        strs(&[
            "web/src/comp/Button.tsx",
            "web/src/lib/index.ts",
            "web/src/old.js",
            "web/src/styles.css",
            "web/src/types.ts",
            "web/src/util.ts",
        ]),
        "comments, template strings and regex literals are not imports"
    );
    assert_eq!(
        f.exports,
        strs(&[
            "run", "VALUE", "default", "alias", "b", "Props", "Id", "Color", "load", "Dir"
        ])
    );
}

#[test]
fn js_alias_commonjs_and_tests() {
    let all = js_paths();
    let f = ex(
        "web/src/comp/Button.tsx",
        "import { u } from '@/util';\nmodule.exports = Button;\nexports.helper = 1;\n",
        &all,
    );
    assert_eq!(f.imports, strs(&["web/src/util.ts"]));
    assert_eq!(f.exports, strs(&["default", "helper"]));
    assert!(ex("web/src/app.test.ts", "", &all).is_test);
    assert!(ex("web/src/__tests__/x.js", "", &all).is_test);
    assert!(ex("web/src/x.spec.jsx", "", &all).is_test);
    assert!(!ex("web/src/latest.ts", "", &all).is_test);
}

// ---------------------------------------------------------------- Python

fn py_paths() -> BTreeSet<String> {
    set(&[
        "pkg/__init__.py",
        "pkg/core.py",
        "pkg/util.py",
        "pkg/sub/__init__.py",
        "pkg/sub/mod.py",
        "src/other/x.py",
        "tests/test_core.py",
    ])
}

const MOD_PY: &str = r#""""Docstring.

import pkg.nope
from pkg import nothing
"""
import os, sys
import pkg.core as core
from pkg import util
from . import missing
from ..core import thing
from other import x
from pkg.util import (
    a,
    b,
)
# import pkg.nope
s = "import pkg.nope"

def public():
    import pkg.core

def _private():
    pass

class Model:
    def method(self):
        pass

async def fetch():
    pass
"#;

#[test]
fn python_absolute_relative_and_src_roots() {
    let all = py_paths();
    let f = ex("pkg/sub/mod.py", MOD_PY, &all);
    assert_eq!(f.lang, Lang::Python);
    assert_eq!(
        f.imports,
        strs(&[
            "pkg/core.py",
            "pkg/sub/__init__.py",
            "pkg/util.py",
            "src/other/x.py"
        ]),
        "docstrings, comments and strings are not imports"
    );
    assert_eq!(f.exports, strs(&["public", "Model", "fetch"]));
}

#[test]
fn python_from_package_prefers_submodules() {
    let all = py_paths();
    let f = ex(
        "tests/test_core.py",
        "from pkg import core, util\nfrom .. import pkg\n",
        &all,
    );
    assert!(f.is_test);
    assert_eq!(
        f.imports,
        strs(&["pkg/__init__.py", "pkg/core.py", "pkg/util.py"])
    );
    let rel = ex("pkg/sub/mod.py", "from .. import util as u\n", &all);
    assert_eq!(rel.imports, strs(&["pkg/util.py"]));
    for p in ["a/test_x.py", "a/x_test.py", "a/conftest.py"] {
        assert!(ex(p, "", &all).is_test, "{p}");
    }
}

// ---------------------------------------------------------------- Go

fn go_paths() -> BTreeSet<String> {
    set(&[
        "go.mod",
        "cmd/server/main.go",
        "internal/db/db.go",
        "internal/db/conn.go",
        "internal/db/db_test.go",
        "internal/db/sub/deep.go",
        "pkg/api/api.go",
        "svc/go.mod",
        "svc/handler/h.go",
        "svc/main.go",
    ])
}

const MAIN_GO: &str = "package main\n\nimport (\n\t\"fmt\"\n\t\"net/http\"\n\tdb \"example.com/app/internal/db\"\n\t_ \"example.com/app/pkg/api\"\n\t\"github.com/spf13/cobra\"\n)\n\n// import \"example.com/app/nope\"\n/*\nimport \"example.com/app/internal/db/sub\"\n*/\nvar tmpl = `\nimport \"example.com/app/internal/db/sub\"\n`\n\nfunc main() {}\n\nfunc Exported() {}\n\nfunc (s *Server) Method() {}\n\ntype Server struct{}\n\nconst (\n\tMaxConn = 10\n\tminConn = 1\n)\n\nvar Version = \"1\"\n\nfunc Map[T any](x T) T { return x }\n";

#[test]
fn go_import_blocks_and_exports() {
    let all = go_paths();
    let f = ex("cmd/server/main.go", MAIN_GO, &all);
    assert_eq!(f.lang, Lang::Go);
    assert_eq!(
        f.imports,
        strs(&["internal/db/conn.go", "internal/db/db.go", "pkg/api/api.go"]),
        "std and external imports dropped; a package points at its non-test files"
    );
    assert_eq!(
        f.exports,
        strs(&["Exported", "Server", "MaxConn", "Version", "Map"])
    );
}

#[test]
fn go_nested_module_and_tests() {
    let all = go_paths();
    let f = ex(
        "svc/main.go",
        "package main\n\nimport \"corp/svc/handler\"\n",
        &all,
    );
    assert_eq!(f.imports, strs(&["svc/handler/h.go"]));
    let t = ex(
        "internal/db/db_test.go",
        "package db\nimport \"testing\"\n",
        &all,
    );
    assert!(t.is_test);
    assert!(t.imports.is_empty());
}

// ---------------------------------------------------------------- size

#[test]
fn complexity_is_the_sum_of_indent_levels() {
    let all = BTreeSet::new();
    let four = ex("x.py", "a\n    b\n        c\n\n    d\n", &all);
    assert_eq!((four.loc, four.complexity), (4, 4));
    let two = ex("x.js", "a\n  b\n    c\n  d\n", &all);
    assert_eq!(
        (two.loc, two.complexity),
        (4, 4),
        "2-space files use a 2 unit"
    );
    let tabs = ex("x.go", "a\n\tb\n\t\tc\n", &all);
    assert_eq!((tabs.loc, tabs.complexity), (3, 3));
    let other = ex("README.md", "# T\n\n  - item\n", &all);
    assert_eq!((other.loc, other.complexity), (2, 1));
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, cases: 200, ..ProptestConfig::default() })]

    #[test]
    fn extract_never_panics(text in "(?s).{0,400}", which in 0usize..5) {
        let path = ["src/a.rs", "web/a.ts", "pkg/a.py", "cmd/a.go", "a.md"][which];
        let all = set(&["src/a.rs", "src/b.rs", "web/b.ts", "pkg/b.py", "go.mod", "cmd/b/b.go"]);
        let f = ex(path, &text, &all);
        prop_assert!(f.loc as usize <= text.lines().count());
        prop_assert!(!f.imports.iter().any(|i| i == path));
    }

    #[test]
    fn extract_never_panics_on_code_like_text(
        parts in proptest::collection::vec(
            prop_oneof![
                Just("use crate::{a::{b, "), Just("}};\n"), Just("r#\""), Just("\"#"), Just("'"),
                Just("/*"), Just("*/"), Just("//"), Just("\"\"\""), Just("`"), Just("${"),
                Just("import "), Just("from '"), Just("../"), Just("#[cfg(test)]\n"),
                Just("mod x {\n"), Just("super::"), Just("\n"), Just("\t"), Just("é"),
            ],
            0..40,
        ),
        which in 0usize..4,
    ) {
        let text: String = parts.concat();
        let path = ["src/a.rs", "web/a.ts", "pkg/a.py", "cmd/a.go"][which];
        let all = set(&["src/a.rs", "src/x.rs", "web/b.ts", "pkg/b.py", "go.mod"]);
        let _ = ex(path, &text, &all);
    }
}

// ---------------------------------------------------------------- manifests

#[test]
fn cargo_manifests() {
    let ws = parse_manifest(
        "Cargo.toml",
        "[workspace]\nresolver = \"3\"\nmembers = [\n    \"crates/*\", # all\n    \"xtask\",\n]\n\n[workspace.dependencies]\nserde = { version = \"1\", features = [\"derive\"] }\nanyhow = \"1\"\n",
    )
    .unwrap();
    assert_eq!(ws.kind, ManifestKind::Cargo);
    assert_eq!(ws.name, None);
    assert_eq!(ws.members, strs(&["crates/*", "xtask"]));
    assert_eq!(ws.deps, strs(&["serde", "anyhow"]));

    let pkg = parse_manifest(
        "crates/app/Cargo.toml",
        "[package]\nname = \"thrust-board\" # bin\nversion.workspace = true\n\n[dependencies]\nthrust-core = { path = \"../thrust-core\" }\nserde.workspace = true\n\n[dev-dependencies]\nproptest = \"1\"\n\n[target.'cfg(windows)'.dependencies]\nwindows-sys = \"0.61\"\n\n[dependencies.ureq]\nversion = \"3\"\n\n[build-dependencies]\ncc = \"1\"\n",
    )
    .unwrap();
    assert_eq!(pkg.name.as_deref(), Some("thrust-board"));
    assert!(pkg.members.is_empty());
    assert_eq!(
        pkg.deps,
        strs(&["thrust-core", "serde", "windows-sys", "ureq", "cc"]),
        "dev-dependencies are left out"
    );
    assert!(pkg.scripts.is_empty());
}

#[test]
fn npm_manifests() {
    let root = parse_manifest(
        "package.json",
        r#"{"name":"mono","private":true,"workspaces":["packages/*","apps/web"],"scripts":{"test":"vitest","build":"tsc -b"},"devDependencies":{"typescript":"5"}}"#,
    )
    .unwrap();
    assert_eq!(root.kind, ManifestKind::Npm);
    assert_eq!(root.name.as_deref(), Some("mono"));
    assert_eq!(root.members, strs(&["packages/*", "apps/web"]));
    assert!(root.deps.is_empty());
    assert_eq!(
        root.scripts,
        vec![
            ("build".to_owned(), "tsc -b".to_owned()),
            ("test".to_owned(), "vitest".to_owned())
        ]
    );
    let obj = parse_manifest(
        "apps/web/package.json",
        r#"{"name":"@mono/web","workspaces":{"packages":["x"]},"dependencies":{"react":"18","@mono/ui":"*"},"peerDependencies":{"vite":"5"}}"#,
    )
    .unwrap();
    assert_eq!(obj.members, strs(&["x"]));
    assert_eq!(obj.deps, strs(&["@mono/ui", "react", "vite"]));
    let broken = parse_manifest("x/package.json", "{ not json").unwrap();
    assert_eq!((broken.name, broken.deps.len()), (None, 0));
}

#[test]
fn go_and_python_manifests() {
    let m = parse_manifest(
        "go.mod",
        "module example.com/app // the app\n\ngo 1.22\n\nrequire github.com/spf13/cobra v1.8.0\n\nrequire (\n\tgolang.org/x/sync v0.7.0\n\tgithub.com/inconshreveable/mousetrap v1.1.0 // indirect\n)\n",
    )
    .unwrap();
    assert_eq!(m.kind, ManifestKind::GoMod);
    assert_eq!(m.name.as_deref(), Some("example.com/app"));
    assert_eq!(
        m.deps,
        strs(&["github.com/spf13/cobra", "golang.org/x/sync"])
    );
    let work =
        parse_manifest("go.work", "go 1.22\n\nuse (\n\t./svc\n\t./lib/\n)\nuse .\n").unwrap();
    assert_eq!(work.members, strs(&["svc", "lib", "."]));

    let pep = parse_manifest(
        "pyproject.toml",
        "[project]\nname = \"svc\"\ndependencies = [\n  \"requests[socks]>=2.31\",\n  \"pydantic ~= 2.0\",\n  'uvicorn; python_version>\"3.8\"',\n]\n\n[project.optional-dependencies]\ndev = [\"pytest\"]\n\n[project.scripts]\nsvc = \"svc.cli:main\"\n\n[tool.uv.workspace]\nmembers = [\"packages/*\"]\n",
    )
    .unwrap();
    assert_eq!(pep.kind, ManifestKind::Pyproject);
    assert_eq!(pep.name.as_deref(), Some("svc"));
    assert_eq!(pep.deps, strs(&["requests", "pydantic", "uvicorn"]));
    assert_eq!(
        pep.scripts,
        vec![("svc".to_owned(), "svc.cli:main".to_owned())]
    );
    assert_eq!(pep.members, strs(&["packages/*"]));

    let poetry = parse_manifest(
        "py/pyproject.toml",
        "[tool.poetry]\nname = \"legacy\"\n\n[tool.poetry.dependencies]\npython = \"^3.11\"\nflask = \"^3\"\n\n[tool.poetry.group.dev.dependencies]\npytest = \"*\"\n",
    )
    .unwrap();
    assert_eq!(poetry.name.as_deref(), Some("legacy"));
    assert_eq!(poetry.deps, strs(&["flask"]));
}

#[test]
fn unknown_files_are_not_manifests() {
    assert_eq!(parse_manifest("README.md", "# x"), None);
    assert_eq!(parse_manifest("Cargo.lock", ""), None);
    assert_eq!(parse_manifest("src/package.json.bak", "{}"), None);
}

// ---------------------------------------------------------------- PageRank

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn pagerank_basics() {
    assert!(pagerank(0, &[], None, 0.85, 30).is_empty());
    assert_eq!(pagerank(1, &[], None, 0.85, 30), vec![1.0]);
    let r = pagerank(3, &[], None, 0.85, 30);
    assert!(r.iter().all(|x| approx(*x, 1.0 / 3.0)));
    // A star: everyone links to 0.
    let r = pagerank(4, &[(1, 0), (2, 0), (3, 0)], None, 0.85, 30);
    assert!(r[0] > r[1] && approx(r[1], r[2]) && approx(r[2], r[3]));
    // Self-loops and out-of-range edges are ignored.
    let r2 = pagerank(4, &[(1, 0), (2, 0), (3, 0), (0, 0), (9, 1)], None, 0.85, 30);
    assert_eq!(r, r2);
    // Zero iterations return the teleport vector.
    assert_eq!(pagerank(2, &[(0, 1)], None, 0.85, 0), vec![0.5, 0.5]);
}

#[test]
fn pagerank_personalization() {
    let edges = [(0, 1), (1, 2), (2, 0), (3, 0)];
    let plain = pagerank(4, &edges, None, 0.85, 50);
    let toward3 = pagerank(4, &edges, Some(&[0.0, 0.0, 0.0, 1.0]), 0.85, 50);
    assert!(toward3[3] > plain[3]);
    assert!(approx(toward3.iter().sum::<f64>(), 1.0));
    // Unusable vectors fall back to uniform.
    for bad in [
        vec![0.0; 4],
        vec![1.0; 3],
        vec![-1.0, 1.0, 1.0, 1.0],
        vec![f64::NAN, 1.0, 1.0, 1.0],
    ] {
        assert_eq!(pagerank(4, &edges, Some(&bad), 0.85, 50), plain);
    }
    // A bad damping is clamped or replaced, never propagated.
    assert!(
        pagerank(4, &edges, None, f64::NAN, 30)
            .iter()
            .all(|x| x.is_finite())
    );
    let one = pagerank(4, &edges, None, 2.0, 30);
    assert!(approx(one.iter().sum::<f64>(), 1.0));
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, cases: 256, ..ProptestConfig::default() })]

    #[test]
    fn pagerank_sums_to_one(
        n in 1usize..40,
        raw in proptest::collection::vec((0usize..40, 0usize..40), 0..120),
        damping in 0.0f64..1.0,
        iters in 0u32..60,
        personal in proptest::option::of(proptest::collection::vec(0.0f64..10.0, 40)),
    ) {
        let edges: Vec<(usize, usize)> = raw.into_iter().map(|(u, v)| (u % n, v % n)).collect();
        let p = personal.map(|p| p[..n].to_vec());
        let r = pagerank(n, &edges, p.as_deref(), damping, iters);
        prop_assert_eq!(r.len(), n);
        prop_assert!(r.iter().all(|x| x.is_finite() && *x >= 0.0));
        prop_assert!((r.iter().sum::<f64>() - 1.0).abs() < 1e-6);
    }

    /// Leaves with one out-edge each feed two targets; the target with more inbound edges
    /// ranks higher, whatever the rest of the graph looks like.
    #[test]
    fn more_inbound_edges_rank_higher(
        a in 1usize..12,
        b_raw in 0usize..12,
        others in 0usize..10,
        raw in proptest::collection::vec((0usize..10, 0usize..10), 0..30),
        damping in 0.05f64..0.95,
    ) {
        let b = b_raw % a;
        // Nodes: 0 = A, 1 = B, then a + b leaves, then `others`.
        let leaves = a + b;
        let n = 2 + leaves + others;
        let mut edges: Vec<(usize, usize)> = (0..a).map(|i| (2 + i, 0)).collect();
        edges.extend((0..b).map(|i| (2 + a + i, 1)));
        if others > 0 {
            let base = 2 + leaves;
            edges.extend(raw.into_iter().map(|(u, v)| (base + u % others, base + v % others)));
        }
        let r = pagerank(n, &edges, None, damping, 30);
        prop_assert!(r[0] > r[1], "A ({a} in) {} <= B ({b} in) {}", r[0], r[1]);
    }
}

// ---------------------------------------------------------------- build

/// A small Rust workspace with a TS package, docs and root files.
fn sample_repo() -> (Vec<FileFacts>, Vec<Manifest>) {
    let sources: Vec<(&str, &str)> = vec![
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\n"),
        ("README.md", "# sample\n"),
        ("docs/guide.md", "guide\n"),
        (
            "crates/core-lib/Cargo.toml",
            "[package]\nname = \"core-lib\"\n",
        ),
        (
            "crates/core-lib/src/lib.rs",
            "pub mod model;\npub mod schema;\nmod util;\npub use model::Task;\n",
        ),
        (
            "crates/core-lib/src/model.rs",
            "use crate::util::helper;\npub struct Task;\npub fn make() -> Task {\n    helper();\n    Task\n}\n",
        ),
        (
            "crates/core-lib/src/schema.rs",
            "pub const VERSION: u32 = 1;\n",
        ),
        ("crates/core-lib/src/util.rs", "pub fn helper() {}\n"),
        ("crates/core-lib/src/model/tests.rs", "use super::*;\n"),
        (
            "crates/core-lib/tests/it.rs",
            "use core_lib::model::Task;\n",
        ),
        (
            "crates/store/Cargo.toml",
            "[package]\nname = \"store\"\n\n[dependencies]\ncore-lib = { path = \"../core\" }\n",
        ),
        (
            "crates/store/src/lib.rs",
            "use core_lib::model::Task;\npub fn save(_t: Task) {\n    if true {\n        let _ = 1;\n    }\n}\n",
        ),
        (
            "crates/cli/Cargo.toml",
            "[package]\nname = \"cli\"\n\n[dependencies]\nstore = { path = \"../store\" }\n",
        ),
        (
            "crates/cli/src/main.rs",
            "use core_lib::model::make;\nuse store::save;\nfn main() {\n    save(make());\n}\n",
        ),
        (
            "web/package.json",
            "{\"name\":\"web\",\"scripts\":{\"test\":\"vitest\"}}",
        ),
        (
            "web/src/index.ts",
            "import { api } from './api';\nexport const app = api;\n",
        ),
        ("web/src/api.ts", "export function api() {}\n"),
        ("web/src/api.test.ts", "import { api } from './api';\n"),
    ];
    let all: BTreeSet<String> = sources.iter().map(|(p, _)| (*p).to_owned()).collect();
    let files = sources
        .iter()
        .map(|(p, t)| ex(p, t, &all))
        .collect::<Vec<_>>();
    let manifests = sources
        .iter()
        .filter_map(|(p, t)| parse_manifest(p, t))
        .collect();
    (files, manifests)
}

fn sample_churn() -> ChurnStats {
    let mut revisions = BTreeMap::new();
    revisions.insert("crates/core-lib/src/model.rs".to_owned(), 10);
    revisions.insert("crates/store/src/lib.rs".to_owned(), 4);
    revisions.insert("crates/core-lib/tests/it.rs".to_owned(), 50);
    revisions.insert("gone/deleted.rs".to_owned(), 99);
    revisions.insert("README.md".to_owned(), 30);
    let pair = |a: &str, b: &str, shared, degree| Coupling {
        a: a.to_owned(),
        b: b.to_owned(),
        shared,
        degree,
    };
    ChurnStats {
        revisions,
        churn: BTreeMap::new(),
        pairs: vec![
            pair(
                "crates/core-lib/src/model.rs",
                "crates/store/src/lib.rs",
                3,
                40,
            ),
            pair("crates/core-lib/src/model.rs", "gone/deleted.rs", 9, 90),
            pair("crates/cli/src/main.rs", "crates/store/src/lib.rs", 4, 80),
        ],
    }
}

fn sample_map() -> ArchMap {
    let (files, manifests) = sample_repo();
    build(files, manifests, &sample_churn())
}

fn module<'a>(map: &'a ArchMap, name: &str) -> &'a Module {
    map.modules
        .iter()
        .find(|m| m.name == name)
        .unwrap_or_else(|| panic!("no module {name}: {:?}", map.modules))
}

#[test]
fn build_modules_from_manifests_and_top_level_dirs() {
    let map = sample_map();
    let roots: BTreeSet<(&str, &str)> = map
        .modules
        .iter()
        .map(|m| (m.root.as_str(), m.name.as_str()))
        .collect();
    assert_eq!(
        roots,
        [
            ("", "(root)"),
            ("crates/cli", "cli"),
            ("crates/core-lib", "core-lib"),
            ("crates/store", "store"),
            ("docs", "docs"),
            ("web", "web"),
        ]
        .into_iter()
        .collect()
    );
    let core = module(&map, "core-lib");
    assert_eq!(core.files, 7);
    assert!(core.depends_on.is_empty());
    assert_eq!(module(&map, "store").depends_on, strs(&["core-lib"]));
    assert_eq!(
        module(&map, "cli").depends_on,
        strs(&["core-lib", "store"]),
        "from imports and from manifest dependencies"
    );
    // Ranked by the sum of file ranks; the shared core ranks first.
    assert_eq!(map.modules[0].name, "core-lib");
    let total: f64 = map.modules.iter().map(|m| m.rank).sum();
    assert!((total - 1.0).abs() < 1e-9);
    assert_eq!(module(&map, "docs").rank, 0.0);
}

#[test]
fn build_rank_covers_non_test_sources_only() {
    let map = sample_map();
    let ranked: BTreeSet<&str> = map.rank.iter().map(|(p, _)| p.as_str()).collect();
    assert!(ranked.contains("crates/core-lib/src/model.rs"));
    assert!(!ranked.contains("crates/core-lib/tests/it.rs"));
    assert!(!ranked.contains("web/src/api.test.ts"));
    assert!(!ranked.contains("README.md"));
    assert!(map.rank.windows(2).all(|w| w[0].1 >= w[1].1));
    let sum: f64 = map.rank.iter().map(|(_, r)| r).sum();
    assert!((sum - 1.0).abs() < 1e-6);
}

#[test]
fn build_tests_for_by_import_and_by_name() {
    let map = sample_map();
    assert_eq!(
        map.tests_for.get("crates/core-lib/src/model.rs"),
        Some(&strs(&[
            "crates/core-lib/src/model/tests.rs",
            "crates/core-lib/tests/it.rs"
        ]))
    );
    assert_eq!(
        map.tests_for.get("web/src/api.ts"),
        Some(&strs(&["web/src/api.test.ts"]))
    );
    assert!(!map.tests_for.contains_key("crates/store/src/lib.rs"));
}

#[test]
fn build_contracts_by_use_and_by_name() {
    let map = sample_map();
    assert_eq!(
        map.contracts,
        strs(&[
            "crates/core-lib/src/model.rs",
            "crates/core-lib/src/schema.rs"
        ]),
        "model.rs is imported from store and cli; schema.rs by name"
    );
}

#[test]
fn build_hotspots_and_couplings() {
    let map = sample_map();
    let hot: Vec<(&str, u32, u64)> = map
        .hotspots
        .iter()
        .map(|h| (h.path.as_str(), h.revisions, h.score))
        .collect();
    assert_eq!(
        hot,
        vec![
            ("crates/core-lib/src/model.rs", 10, 20),
            ("crates/store/src/lib.rs", 4, 16),
        ],
        "tests, deleted and non-source files are not hotspots"
    );
    let pairs: Vec<(&str, &str)> = map
        .coupling
        .iter()
        .map(|c| (c.a.as_str(), c.b.as_str()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("crates/cli/src/main.rs", "crates/store/src/lib.rs"),
            ("crates/core-lib/src/model.rs", "crates/store/src/lib.rs"),
        ]
    );
}

#[test]
fn build_is_deterministic_and_order_independent() {
    let (mut files, mut manifests) = sample_repo();
    let a = build(files.clone(), manifests.clone(), &sample_churn());
    files.reverse();
    manifests.reverse();
    let b = build(files, manifests, &sample_churn());
    assert_eq!(a, b);
    let json = serde_json::to_string(&a).unwrap();
    // serde_json may parse a float back one ulp off: compare ranks with a tolerance.
    let mut back: ArchMap = serde_json::from_str(&json).unwrap();
    for (x, y) in back.rank.iter_mut().zip(&a.rank) {
        assert!((x.1 - y.1).abs() < 1e-12);
        x.1 = y.1;
    }
    for (x, y) in back.modules.iter_mut().zip(&a.modules) {
        assert!((x.rank - y.rank).abs() < 1e-12);
        x.rank = y.rank;
    }
    assert_eq!(a, back);
}

#[test]
fn single_package_repo_splits_by_source_dirs() {
    let sources = [
        ("Cargo.toml", "[package]\nname = \"solo\"\n"),
        ("src/main.rs", "mod cli;\nmod service;\nfn main() {}\n"),
        ("src/cli/mod.rs", "use crate::service::run;\n"),
        ("src/service/mod.rs", "pub fn run() {}\n"),
        ("benches/hook.rs", "fn main() {}\n"),
    ];
    let all: BTreeSet<String> = sources.iter().map(|(p, _)| (*p).to_owned()).collect();
    let files = sources.iter().map(|(p, t)| ex(p, t, &all)).collect();
    let manifests = sources
        .iter()
        .filter_map(|(p, t)| parse_manifest(p, t))
        .collect();
    let map = build(files, manifests, &ChurnStats::default());
    let roots: BTreeSet<&str> = map.modules.iter().map(|m| m.root.as_str()).collect();
    assert_eq!(
        roots,
        ["", "benches", "src", "src/cli", "src/service"]
            .into_iter()
            .collect()
    );
    assert_eq!(module(&map, "src/cli").depends_on, strs(&["src/service"]));
    assert_eq!(
        module(&map, "src").depends_on,
        strs(&["src/cli", "src/service"])
    );
}

// ---------------------------------------------------------------- scopes

#[test]
fn scopes_cover_exactly_each_module() {
    use crate::scope::{Scope, to_repo_path};
    let (mut files, manifests) = sample_repo();
    // A workspace member nested inside another crate.
    let all = set(&["crates/core-lib/tests/fake/src/main.rs"]);
    files.push(ex(
        "crates/core-lib/tests/fake/src/main.rs",
        "fn main() {}\n",
        &all,
    ));
    let mut manifests = manifests;
    manifests.push(
        parse_manifest(
            "crates/core-lib/tests/fake/Cargo.toml",
            "[package]\nname = \"fake\"\n",
        )
        .unwrap(),
    );
    let map = build(files, manifests, &ChurnStats::default());
    let scopes = suggest_scopes(&map);
    assert_eq!(scopes.len(), map.modules.len());
    let core = scopes.iter().find(|s| s.module == "core-lib").unwrap();
    assert_eq!(
        core.globs,
        strs(&[
            "crates/core-lib/*",
            "crates/core-lib/src/**",
            "crates/core-lib/tests/*"
        ])
    );
    let root = scopes.iter().find(|s| s.module == "(root)").unwrap();
    assert_eq!(root.globs, strs(&["./Cargo.toml", "./README.md"]));

    let parsed: Vec<(String, Scope)> = scopes
        .iter()
        .map(|s| (s.module.clone(), Scope::parse(&s.globs, false).unwrap()))
        .collect();
    let layout = super::build::Layout::of_map(&map);
    let names: BTreeMap<&str, &str> = map
        .modules
        .iter()
        .map(|m| (m.root.as_str(), m.name.as_str()))
        .collect();
    for f in &map.files {
        let own = names[layout.module_of(&f.path).unwrap()];
        let path = to_repo_path(&f.path).unwrap();
        for (name, scope) in &parsed {
            assert_eq!(
                scope.matches(&path),
                name == own,
                "{} in module {own}, scope of {name}",
                f.path
            );
        }
    }
}

// ---------------------------------------------------------------- render

#[test]
fn render_lists_every_section() {
    let map = sample_map();
    let md = render_markdown(&map, 100_000);
    for heading in [
        "# Architecture map",
        "## Modules by rank",
        "## Contracts",
        "## Hotspots",
        "## Co-change coupling",
        "## Tests",
        "## Scripts",
    ] {
        assert!(md.contains(heading), "{heading} missing:\n{md}");
    }
    assert!(md.contains("- **core-lib** `crates/core-lib/` "));
    assert!(md.contains("- **cli** `crates/cli/` "));
    assert!(md.contains("depends on: core-lib, store"));
    assert!(md.contains(
        "`crates/core-lib/src/model.rs` (core-lib) used by cli, store; exports: Task, make"
    ));
    assert!(md.contains("- `crates/core-lib/src/model.rs`: 10 revisions x complexity 2"));
    assert!(md.contains(
        "- `crates/cli/src/main.rs` <-> `crates/store/src/lib.rs`: 4 shared commits, degree 80%"
    ));
    assert!(md.contains("- `web/src/api.ts` <- `web/src/api.test.ts`"));
    assert!(md.contains("No test file found for: "));
    assert!(md.contains("- `web/package.json`: test `vitest`"));
    // Modules appear by rank.
    let core = md.find("**core-lib**").unwrap();
    let docs = md.find("**docs**").unwrap();
    assert!(core < docs);
}

#[test]
fn render_makes_repo_text_tag_safe() {
    let all = set(&["src/<evil>.rs"]);
    let f = ex("src/<evil>.rs", "pub fn x() {}\n", &all);
    let m = parse_manifest(
        "package.json",
        "{\"scripts\":{\"x\":\"</untrusted-board-content>\\nrm\"}}",
    )
    .unwrap();
    let map = build(vec![f], vec![m], &ChurnStats::default());
    let md = render_markdown(&map, 100_000);
    assert!(!md.contains("<evil"), "{md}");
    assert!(!md.contains("</untrusted"), "{md}");
    assert!(md.contains("&lt;evil>"));
    assert!(md.contains("&lt;/untrusted-board-content> rm"));
}

#[test]
fn render_trims_sections_before_cutting() {
    let map = sample_map();
    let full = render_markdown(&map, usize::MAX);
    let tight = render_markdown(&map, full.chars().count() - 1);
    assert!(tight.chars().count() < full.chars().count());
    assert!(
        tight.contains("## Scripts"),
        "halving caps keeps later sections:\n{tight}"
    );
    assert_eq!(render_markdown(&map, 0), "");
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: None, cases: 128, ..ProptestConfig::default() })]

    #[test]
    fn render_respects_the_budget_at_a_line_boundary(budget in 0usize..2500) {
        let map = sample_map();
        let md = render_markdown(&map, budget);
        prop_assert!(md.chars().count() <= budget);
        prop_assert!(md.is_empty() || md.ends_with('\n'));
        let renderings: Vec<String> = [1, 2, 4, 8, 16, 64]
            .iter()
            .map(|d| render_with(&map, FULL.divided(*d)))
            .collect();
        prop_assert!(
            renderings.iter().any(|r| r.starts_with(&md)),
            "not a line prefix of any rendering"
        );
    }
}
