//! Go scaffold code generation: the declarations and `panic` stubs of the `.go` entries of a
//! plan's `interfaces.spec`, and skipped placeholder tests for its `go test` criteria. Pure:
//! file contents come from the caller's `read`.
//!
//! A package is a directory, so a name any of its files declares is not declared again. An
//! existing file only gets `Append` ops; [`super::ops::apply`] puts their `import` lines below
//! the package clause ([`append`]). `go.mod` is never touched.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::gosig::{
    FileFacts, GoKind, default_name, file_facts, is_name, is_type, parse_go_sig, qualifiers,
    trim_sig,
};
use super::rust::MARKER;
use super::sig::SigError;
use super::{FileOp, OpKind, RepoView, Role, ScaffoldError, ScaffoldPlan};
use crate::plan::{InterfaceSpec, PlanFile, SpecKind};

/// The message a stub of task `key` panics with.
pub fn stub_message(key: &str) -> String {
    format!("not implemented: {key}")
}

/// Standard packages a signature is likely to name, by the name they bind.
const STD: [(&str, &str); 44] = [
    ("atomic", "sync/atomic"),
    ("big", "math/big"),
    ("binary", "encoding/binary"),
    ("bufio", "bufio"),
    ("bytes", "bytes"),
    ("cmp", "cmp"),
    ("context", "context"),
    ("csv", "encoding/csv"),
    ("driver", "database/sql/driver"),
    ("errors", "errors"),
    ("exec", "os/exec"),
    ("filepath", "path/filepath"),
    ("fmt", "fmt"),
    ("fs", "io/fs"),
    ("hash", "hash"),
    ("heap", "container/heap"),
    ("hex", "encoding/hex"),
    ("http", "net/http"),
    ("io", "io"),
    ("iter", "iter"),
    ("json", "encoding/json"),
    ("list", "container/list"),
    ("log", "log"),
    ("maps", "maps"),
    ("math", "math"),
    ("net", "net"),
    ("netip", "net/netip"),
    ("os", "os"),
    ("path", "path"),
    ("reflect", "reflect"),
    ("regexp", "regexp"),
    ("sha256", "crypto/sha256"),
    ("slices", "slices"),
    ("slog", "log/slog"),
    ("sort", "sort"),
    ("sql", "database/sql"),
    ("strconv", "strconv"),
    ("strings", "strings"),
    ("sync", "sync"),
    ("testing", "testing"),
    ("time", "time"),
    ("tls", "crypto/tls"),
    ("unicode", "unicode"),
    ("url", "net/url"),
];

fn refuse<T>(why: String) -> Result<T, ScaffoldError> {
    Err(ScaffoldError::Sig(SigError(why)))
}

fn dir_of(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(d, _)| d)
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_owned()
    } else if name.is_empty() {
        dir.to_owned()
    } else {
        format!("{dir}/{name}")
    }
}

fn safe_path(p: &str) -> bool {
    let b = p.as_bytes();
    !(p.is_empty()
        || p.starts_with('/')
        || (b.len() >= 2 && b[1] == b':')
        || p.split('/').any(|s| s == ".." || s == "." || s.is_empty()))
}

/// The Go module directories of `files`: those holding a `go.mod`, `""` for the root.
fn module_dirs(files: &BTreeSet<String>) -> BTreeSet<&str> {
    files
        .iter()
        .filter(|f| *f == "go.mod" || f.ends_with("/go.mod"))
        .map(|f| dir_of(f))
        .collect()
}

/// The directory of the nearest `go.mod` above `path`.
pub fn module_of<'a>(files: &'a BTreeSet<String>, path: &str) -> Option<&'a str> {
    let dirs = module_dirs(files);
    let mut d = dir_of(path);
    loop {
        if let Some(m) = dirs.get(d) {
            return Some(m);
        }
        if d.is_empty() {
            return None;
        }
        d = dir_of(d);
    }
}

/// The repo as the generator sees it, with each file read once.
struct Repo<'a> {
    files: BTreeSet<String>,
    read: &'a dyn Fn(&str) -> Option<String>,
    facts: RefCell<BTreeMap<String, Rc<FileFacts>>>,
}

impl Repo<'_> {
    fn facts(&self, path: &str) -> Rc<FileFacts> {
        if let Some(f) = self.facts.borrow().get(path) {
            return f.clone();
        }
        let f = Rc::new(file_facts(&(self.read)(path).unwrap_or_default()));
        self.facts.borrow_mut().insert(path.to_owned(), f.clone());
        f
    }

    /// The `.go` files directly in `dir`, test files when `tests`.
    fn go_files<'s>(&'s self, dir: &'s str, tests: bool) -> impl Iterator<Item = &'s String> {
        self.files.iter().filter(move |f| {
            f.ends_with(".go") && f.ends_with("_test.go") == tests && dir_of(f) == dir
        })
    }

    /// The package name of `dir`'s files.
    fn package_of(&self, dir: &str) -> Option<String> {
        // A `main` beside another name is a `//go:build ignore` generator.
        let code = self
            .go_files(dir, false)
            .filter_map(|f| self.facts(f).package.clone())
            .min_by_key(|p| p == "main");
        code.or_else(|| {
            let name = self
                .go_files(dir, true)
                .find_map(|f| self.facts(f).package.clone())?;
            Some(name.strip_suffix("_test").unwrap_or(&name).to_owned())
        })
    }

    fn module_path(&self, module: &str) -> Option<String> {
        let text = (self.read)(&join(module, "go.mod"))?;
        text.lines().find_map(|l| {
            let rest = l.trim().strip_prefix("module ")?;
            let path = rest.split("//").next()?.trim().trim_matches('"');
            (!path.is_empty()).then(|| path.to_owned())
        })
    }

    /// The package name a new file in `dir` takes when the directory has none.
    fn new_package(&self, module: &str, dir: &str, file: &str) -> Option<String> {
        if file == "main.go" {
            return Some("main".to_owned());
        }
        let base = if dir == module {
            default_name(&self.module_path(module)?).to_owned()
        } else {
            dir.rsplit('/').next().unwrap_or(dir).to_owned()
        };
        let name: String = base
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect::<String>()
            .to_ascii_lowercase();
        is_name(&name).then_some(name)
    }

    /// The path to import for the qualifier `q` in a file of `dir`: what the package's files
    /// import under that name, else the module's own package of that name, else the standard
    /// library, else what another file of the module imports under it.
    fn import_path(
        &self,
        module: &str,
        dir: &str,
        q: &str,
        planned: &BTreeMap<String, String>,
    ) -> Option<String> {
        let imported = |files: Vec<&String>| -> BTreeSet<String> {
            files
                .iter()
                .flat_map(|f| self.facts(f).imports.clone())
                .filter(|(n, _)| n == q)
                .map(|(_, p)| p)
                .collect()
        };
        let only = |mut s: BTreeSet<String>| (s.len() == 1).then(|| s.pop_first()).flatten();
        let near = self.go_files(dir, false).chain(self.go_files(dir, true));
        if let Some(p) = only(imported(near.collect())) {
            return Some(p);
        }
        let ours = |d: &str| {
            let file = join(d, "x.go");
            module_of(&self.files, &file) == Some(module)
                && !d.split('/').any(|s| s == "vendor" || s == "testdata")
        };
        let mut dirs: BTreeSet<&str> = planned.keys().map(String::as_str).collect();
        dirs.extend(
            self.files
                .iter()
                .filter(|f| f.ends_with(".go") && !f.ends_with("_test.go"))
                .map(|f| dir_of(f)),
        );
        let local: BTreeSet<String> = dirs
            .into_iter()
            .filter(|d| *d != dir && ours(d))
            .filter(|d| {
                self.package_of(d)
                    .or_else(|| planned.get(*d).cloned())
                    .as_deref()
                    == Some(q)
            })
            .filter_map(|d| {
                let rel = d.strip_prefix(module).unwrap_or(d).trim_start_matches('/');
                Some(join(&self.module_path(module)?, rel))
            })
            .collect();
        if !local.is_empty() {
            return only(local);
        }
        if let Some((_, p)) = STD.iter().find(|(n, _)| *n == q) {
            return Some((*p).to_owned());
        }
        only(imported(
            self.files
                .iter()
                .filter(|f| f.ends_with(".go") && ours(dir_of(f)))
                .collect(),
        ))
    }
}

/// The declaration a spec entry asks for.
struct Item {
    owner: Option<String>,
    recv: Option<String>,
    name: String,
    is_type: bool,
    text: String,
}

fn struct_body(spec: &InterfaceSpec) -> Result<String, ScaffoldError> {
    if spec.fields.is_empty() {
        return Ok("{}".to_owned());
    }
    let mut s = "{\n".to_owned();
    for f in &spec.fields {
        if !is_name(&f.name) || !is_type(&f.ty) {
            return refuse(format!(
                "`{}`: field `{} {}` is not a Go field",
                spec.name, f.name, f.ty
            ));
        }
        s.push_str(&format!("\t{} {}\n", f.name, f.ty.trim()));
    }
    s.push('}');
    Ok(s)
}

/// The item of `spec`, or `None` when there is nothing to generate.
fn render(spec: &InterfaceSpec) -> Result<Option<Item>, ScaffoldError> {
    let Some(raw) = spec.sig.as_deref() else {
        if !is_name(&spec.name) {
            return Ok(None);
        }
        let text = match spec.kind {
            SpecKind::Type => format!("type {} struct {}\n", spec.name, struct_body(spec)?),
            SpecKind::Trait => format!("type {} interface{{}}\n", spec.name),
            _ => return Ok(None),
        };
        return Ok(Some(Item {
            owner: None,
            recv: None,
            name: spec.name.clone(),
            is_type: true,
            text,
        }));
    };
    let sig = parse_go_sig(raw).map_err(ScaffoldError::Sig)?;
    let head = trim_sig(raw).replace("\r\n", "\n");
    if !spec.fields.is_empty() && sig.kind != GoKind::BareStruct {
        return refuse(format!(
            "`{}`: give `fields` only with a `type X struct` signature without a body",
            spec.name
        ));
    }
    let (owner, text) = match sig.kind {
        GoKind::Func => {
            let Some(key) = spec.implementer.as_deref() else {
                return Ok(None);
            };
            let message = stub_message(key).replace('\\', "\\\\").replace('"', "\\\"");
            (
                Some(key.to_owned()),
                format!("{head} {{\n\tpanic(\"{message}\") // {MARKER}\n}}\n"),
            )
        }
        GoKind::BareStruct => (None, format!("{head} {}\n", struct_body(spec)?)),
        GoKind::BareInterface => (None, format!("{head}{{}}\n")),
        GoKind::Type => (None, format!("{head}\n")),
    };
    Ok(Some(Item {
        owner,
        recv: sig.recv,
        name: sig.name,
        is_type: sig.kind != GoKind::Func,
        text,
    }))
}

/// `(package directory, test name)` of `[cd <dir> &&] go test [-C <dir>] [./pkg] -run <name>`.
pub fn parse_test_cmd(cmd: &str) -> Option<(String, String)> {
    let mut w = cmd.split_whitespace().peekable();
    let mut base = "";
    if w.next_if_eq(&"cd").is_some() {
        base = w.next()?;
        w.next_if_eq(&"&&")?;
    }
    if w.next()? != "go" || w.next()? != "test" {
        return None;
    }
    let (mut pkg, mut run, mut chdir) = (None, None, None);
    while let Some(t) = w.next() {
        match t {
            "-C" => chdir = w.next(),
            "-run" | "--run" => run = w.next(),
            "-count" | "-timeout" | "-tags" | "-p" | "-parallel" | "-cpu" | "-skip" | "-bench"
            | "-benchtime" | "-coverprofile" | "-covermode" | "-o" | "-exec" | "-vet" => {
                w.next();
            }
            "--" | "-args" => break,
            "&&" | "||" | ";" | "|" => return None,
            _ if t.starts_with("-C=") => chdir = Some(&t[3..]),
            _ if t.starts_with("-run=") => run = Some(&t[5..]),
            _ if t.starts_with('-') => {}
            _ if pkg.is_none() => pkg = Some(t),
            _ => return None,
        }
    }
    let unquote = |s: &str| s.trim_matches(['\'', '"']).to_owned();
    let name = unquote(run?);
    let name = name.trim_start_matches('^').trim_end_matches('$');
    let pkg = unquote(pkg.unwrap_or("."));
    if pkg != "." && !pkg.starts_with("./") || pkg.contains("...") {
        return None;
    }
    let dir: Vec<String> = [base, chdir.unwrap_or(""), &pkg]
        .iter()
        .flat_map(|p| {
            unquote(p)
                .replace('\\', "/")
                .split('/')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|s| !s.is_empty() && s != ".")
        .collect();
    let rest = name.strip_prefix("Test")?;
    let ok = is_name(name) && !rest.starts_with(char::is_lowercase);
    (ok && !dir.iter().any(|s| s == "..")).then(|| (dir.join("/"), name.to_owned()))
}

fn import_line(path: &str, q: &str) -> String {
    if default_name(path) == q {
        format!("\"{path}\"")
    } else {
        format!("{q} \"{path}\"")
    }
}

/// A new file's text: package clause, imports and `body`.
fn new_file(package: &str, imports: &[String], body: &str) -> String {
    let imports = match imports {
        [] => String::new(),
        [one] => format!("import {one}\n\n"),
        many => format!("import (\n\t{}\n)\n\n", many.join("\n\t")),
    };
    format!("package {package}\n\n{imports}{body}")
}

/// What an op adds to an existing file: the `import` lines, then `body`.
fn addition(imports: &[String], body: &str) -> String {
    let mut out: String = imports.iter().map(|i| format!("import {i}\n")).collect();
    out.push('\n');
    out.push_str(body);
    out
}

/// `cur` with `add` (as [`addition`] makes it): each import not there yet goes below the last
/// import or the package clause, the rest at the end.
pub(super) fn append(cur: &str, add: &str) -> String {
    let have = file_facts(cur);
    let mut imports = Vec::new();
    let mut body = add;
    while let Some(rest) = body.strip_prefix("import ") {
        let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
        let bound = file_facts(&format!("import {line}\n")).imports;
        if !bound.iter().all(|i| have.imports.contains(i)) {
            imports.push(format!("import {line}"));
        }
        body = after;
    }
    let mut out = cur.to_owned();
    if !imports.is_empty() {
        let lines: Vec<&str> = cur.lines().collect();
        let at = have.import_line.map_or(0, |l| (l + 1).min(lines.len()));
        out = lines[..at].iter().map(|l| format!("{l}\n")).collect();
        out.push_str(&format!("\n{}\n", imports.join("\n")));
        out.extend(lines[at..].iter().map(|l| format!("{l}\n")));
    }
    let body = body.trim();
    if body.is_empty() || out.contains(body) {
        return out;
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    format!("{out}\n{body}\n")
}

/// The Go part of the scaffold of `plan` over `repo`, reading existing files through `read`.
pub fn generate(
    plan: &PlanFile,
    repo: &RepoView,
    read: &dyn Fn(&str) -> Option<String>,
) -> Result<ScaffoldPlan, ScaffoldError> {
    let repo = Repo {
        files: repo.files.iter().map(|f| f.replace('\\', "/")).collect(),
        read,
        facts: RefCell::default(),
    };

    // The items by file, each name once per package.
    let mut by_file: BTreeMap<String, Vec<Item>> = BTreeMap::new();
    let mut planned: BTreeMap<(String, Option<String>, String), String> = BTreeMap::new();
    for task in &plan.tasks {
        for spec in task.interface_spec() {
            if !matches!(spec.kind, SpecKind::Fn | SpecKind::Type | SpecKind::Trait) {
                continue;
            }
            let Some(at) = spec.at.as_deref().map(|a| a.replace('\\', "/")) else {
                continue;
            };
            if !safe_path(&at) || !at.ends_with(".go") || at.ends_with("_test.go") {
                continue;
            }
            let Some(item) = render(&spec)? else {
                continue;
            };
            if module_of(&repo.files, &at).is_none() {
                return refuse(format!("`{at}` is in no Go module: no go.mod above it"));
            }
            let dir = dir_of(&at);
            let declared = repo.go_files(dir, false).any(|f| {
                repo.facts(f)
                    .decls
                    .iter()
                    .any(|(r, n)| *r == item.recv && *n == item.name)
            });
            if declared {
                continue;
            }
            let key = (dir.to_owned(), item.recv.clone(), item.name.clone());
            match planned.get(&key) {
                Some(t) if *t == item.text => continue,
                Some(_) => {
                    return refuse(format!(
                        "`{}` is specified twice in package `{dir}` with different signatures",
                        item.name
                    ));
                }
                None => {}
            }
            planned.insert(key, item.text.clone());
            by_file.entry(at).or_default().push(item);
        }
    }

    // A method needs its receiver type in the package.
    for (at, items) in &by_file {
        let dir = dir_of(at);
        for recv in items.iter().filter_map(|i| i.recv.as_ref()) {
            let in_spec = by_file
                .iter()
                .filter(|(p, _)| dir_of(p) == dir)
                .any(|(_, is)| is.iter().any(|i| i.is_type && i.name == *recv));
            let in_repo = repo
                .go_files(dir, false)
                .any(|f| repo.facts(f).types.contains(recv));
            if !in_spec && !in_repo {
                return refuse(format!(
                    "`{at}`: no type `{recv}` in package `{dir}` for its method; add it to `interfaces.spec`"
                ));
            }
        }
    }

    // Each directory's package name.
    let mut packages: BTreeMap<String, String> = BTreeMap::new();
    for at in by_file.keys() {
        let dir = dir_of(at);
        let module = module_of(&repo.files, at).unwrap_or_default();
        let file = at.rsplit('/').next().unwrap_or(at);
        let Some(name) = repo
            .package_of(dir)
            .or_else(|| packages.get(dir).cloned())
            .or_else(|| repo.new_package(module, dir, file))
        else {
            return refuse(format!("`{at}`: no package name can be made for `{dir}`"));
        };
        packages.insert(dir.to_owned(), name);
    }

    let mut out = ScaffoldPlan::default();
    for (at, items) in &by_file {
        let dir = dir_of(at);
        let module = module_of(&repo.files, at).unwrap_or_default();
        let exists = repo.files.contains(at);
        let mut body: Vec<&str> = items.iter().map(|i| i.text.as_str()).collect();
        // A new program needs a `main`.
        let needs_main = packages[dir] == "main"
            && repo.go_files(dir, false).next().is_none()
            && !by_file
                .iter()
                .filter(|(p, _)| dir_of(p) == dir)
                .any(|(_, is)| is.iter().any(|i| i.recv.is_none() && i.name == "main"))
            && by_file.keys().find(|p| dir_of(p) == dir) == Some(at);
        if needs_main {
            body.push("func main() {}\n");
        }
        let body = body.join("\n");
        let mut imports = Vec::new();
        let own = if exists {
            repo.facts(at).imports.clone()
        } else {
            Vec::new()
        };
        for q in qualifiers(&body) {
            if own.iter().any(|(n, _)| *n == q) {
                continue;
            }
            let Some(path) = repo.import_path(module, dir, &q, &packages) else {
                return refuse(format!(
                    "`{at}`: cannot tell which package `{q}` is; import it in the file first"
                ));
            };
            imports.push(import_line(&path, &q));
        }
        imports.sort_by(|a, b| a.rsplit(' ').next().cmp(&b.rsplit(' ').next()));
        let mut owners: Vec<&Option<String>> = items.iter().map(|i| &i.owner).collect();
        owners.dedup();
        let owner = match owners.as_slice() {
            [o] => (*o).clone(),
            _ => None,
        };
        if !exists && items.iter().all(|i| i.owner.is_none()) {
            out.frozen.push(at.clone());
        }
        out.ops.push(FileOp {
            path: at.clone(),
            kind: if exists {
                OpKind::Append
            } else {
                OpKind::Create
            },
            role: Role::Source,
            content: if exists {
                addition(&imports, &body)
            } else {
                new_file(&packages[dir], &imports, &body)
            },
            owner,
        });
    }

    // Skipped placeholders for criteria tests, one file per package and task.
    let mut tests: BTreeMap<String, (String, String, Vec<String>)> = BTreeMap::new();
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for task in &plan.tasks {
        for c in task.criteria.iter().flatten() {
            let Some((dir, name)) = c.test.as_deref().and_then(parse_test_cmd) else {
                continue;
            };
            let stem: String = task
                .key
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect::<String>()
                .to_ascii_lowercase();
            let stem = stem.trim_start_matches('_');
            let path = join(&dir, &format!("{stem}_scaffold_test.go"));
            let Some(module) = module_of(&repo.files, &path) else {
                continue;
            };
            let declared = repo.go_files(&dir, true).any(|f| {
                repo.facts(f)
                    .decls
                    .iter()
                    .any(|(r, n)| r.is_none() && *n == name)
            });
            if declared || !seen.insert((dir.clone(), name.clone())) {
                continue;
            }
            let Some(package) = packages
                .get(&dir)
                .cloned()
                .or_else(|| repo.package_of(&dir))
                .or_else(|| repo.new_package(module, &dir, ""))
            else {
                continue;
            };
            let reason = format!("{MARKER}:{}:{}", task.key, c.id)
                .replace('\\', "\\\\")
                .replace('"', "\\\"");
            tests
                .entry(path)
                .or_insert_with(|| (package, task.key.clone(), Vec::new()))
                .2
                .push(format!(
                    "func {name}(t *testing.T) {{\n\tt.Skip(\"{reason}\")\n}}\n"
                ));
        }
    }
    let testing = ["\"testing\"".to_owned()];
    for (path, (package, key, funcs)) in tests {
        let body = funcs.join("\n");
        let exists = repo.files.contains(&path);
        out.ops.push(FileOp {
            kind: if exists {
                OpKind::Append
            } else {
                OpKind::Create
            },
            role: Role::Test,
            content: if exists {
                addition(&testing, &body)
            } else {
                new_file(&package, &testing, &body)
            },
            owner: Some(key),
            path,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::parse_plan_file;
    use crate::scaffold::ops;
    use serde_json::{Value, json};

    fn plan(spec: Value, criteria: Value) -> PlanFile {
        parse_plan_file(
            &json!({"tasks": [{
                "key": "core", "title": "Core", "acceptance": "ok", "writeScope": ["redis/**"], "dependsOnKeys": [], "workflowId": "w",
                "criteria": criteria, "interfaces": {"spec": spec},
            }]})
            .to_string(),
        )
        .unwrap()
    }

    fn spec(at: &str, sig: &str) -> Value {
        json!({"kind": "fn", "name": "x", "at": at, "sig": sig, "implementer": "core"})
    }

    fn tree(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect()
    }

    fn run(
        tree: &BTreeMap<String, String>,
        plan: &PlanFile,
    ) -> Result<ScaffoldPlan, ScaffoldError> {
        let repo = RepoView {
            files: tree.keys().cloned().collect(),
        };
        generate(plan, &repo, &|p| tree.get(p).cloned())
    }

    const MOD: (&str, &str) = ("redis/go.mod", "module example.com/redis\n\ngo 1.22\n");

    #[test]
    fn a_new_package_gets_clause_imports_stubs_and_frozen_types() {
        let t = tree(&[MOD]);
        let p = plan(
            json!([
                {"kind": "type", "name": "Value", "at": "redis/resp/value.go",
                 "sig": "type Value struct",
                 "fields": [{"name": "Kind", "ty": "byte"}, {"name": "At", "ty": "time.Time"}]},
                {"kind": "trait", "name": "Store", "at": "redis/store/store.go",
                 "sig": "type Store interface { Get(ctx context.Context, k string) (resp.Value, error) }"},
                spec("redis/resp/parse.go", "func Parse(r *bufio.Reader) (Value, error)"),
                spec("redis/resp/parse.go", "func (v *Value) String() string"),
            ]),
            json!([]),
        );
        let sp = run(&t, &p).unwrap();
        let after = ops::apply(&BTreeMap::new(), &sp.ops);
        assert_eq!(
            after["redis/resp/parse.go"],
            "package resp\n\nimport \"bufio\"\n\nfunc Parse(r *bufio.Reader) (Value, error) {\n\tpanic(\"not implemented: core\") // thrust-scaffold\n}\n\nfunc (v *Value) String() string {\n\tpanic(\"not implemented: core\") // thrust-scaffold\n}\n"
        );
        assert_eq!(
            after["redis/resp/value.go"],
            "package resp\n\nimport \"time\"\n\ntype Value struct {\n\tKind byte\n\tAt time.Time\n}\n"
        );
        assert!(
            after["redis/store/store.go"].starts_with(
                "package store\n\nimport (\n\t\"context\"\n\t\"example.com/redis/resp\"\n)\n\n"
            ),
            "{}",
            after["redis/store/store.go"]
        );
        assert_eq!(sp.frozen, ["redis/resp/value.go", "redis/store/store.go"]);
    }

    #[test]
    fn existing_files_are_extended_and_declarations_not_repeated() {
        let main = "package main\n\nimport (\n\t\"fmt\"\n)\n\nfunc main() { fmt.Println() }\n";
        let t = tree(&[
            MOD,
            ("redis/main.go", main),
            ("redis/other.go", "package main\n\nfunc Old() {}\n"),
        ]);
        let p = plan(
            json!([
                spec("redis/main.go", "func Serve(w io.Writer) error"),
                spec("redis/main.go", "func Old()"),
            ]),
            json!([]),
        );
        let sp = run(&t, &p).unwrap();
        assert_eq!(sp.ops.len(), 1);
        assert_eq!(sp.ops[0].kind, OpKind::Append);
        let after = ops::apply(&t, &sp.ops);
        assert_eq!(
            after["redis/main.go"],
            "package main\n\nimport (\n\t\"fmt\"\n)\n\nimport \"io\"\n\nfunc main() { fmt.Println() }\n\nfunc Serve(w io.Writer) error {\n\tpanic(\"not implemented: core\") // thrust-scaffold\n}\n"
        );
        assert_eq!(ops::apply(&after, &sp.ops), after);
        assert!(run(&after, &p).unwrap().ops.is_empty());
    }

    #[test]
    fn placeholders_are_skipped_tests_in_the_modules_package() {
        let t = tree(&[
            MOD,
            ("redis/resp/a.go", "package resp\n"),
            (
                "redis/resp/a_test.go",
                "package resp\n\nimport \"testing\"\n\nfunc TestOld(t *testing.T) {}\n",
            ),
        ]);
        let c = |id: &str, test: &str| json!({"id": id, "text": "x", "test": test});
        let p = plan(
            json!([]),
            json!([
                c("c1", "cd redis && go test ./resp -run '^TestParse$'"),
                c("c2", "go test -C redis -count=1 ./resp -run=TestEncode"),
                c("c3", "go test ./redis/resp -run TestOld"),
                c("c4", "go test ./elsewhere -run TestNoModule"),
                c("c5", "go test ./redis/... -run TestAll"),
            ]),
        );
        let sp = run(&t, &p).unwrap();
        assert_eq!(sp.ops.len(), 1, "{:?}", sp.ops);
        assert_eq!(sp.ops[0].path, "redis/resp/core_scaffold_test.go");
        assert_eq!(sp.ops[0].role, Role::Test);
        assert_eq!(
            sp.ops[0].content,
            "package resp\n\nimport \"testing\"\n\nfunc TestParse(t *testing.T) {\n\tt.Skip(\"thrust-scaffold:core:c1\")\n}\n\nfunc TestEncode(t *testing.T) {\n\tt.Skip(\"thrust-scaffold:core:c2\")\n}\n"
        );
    }

    #[test]
    fn a_generator_file_does_not_name_the_package() {
        let t = tree(&[
            MOD,
            ("redis/resp/gen.go", "//go:build ignore\n\npackage main\n"),
            ("redis/resp/value.go", "package resp\n"),
        ]);
        let p = plan(json!([spec("redis/resp/z.go", "func F()")]), json!([]));
        let sp = run(&t, &p).unwrap();
        assert!(sp.ops[0].content.starts_with("package resp\n"));
    }

    #[test]
    fn what_cannot_compile_is_refused() {
        let t = tree(&[MOD]);
        for (s, why) in [
            (spec("redis/a.go", "func F() {}"), "body"),
            (spec("redis/a.go", "func (s *Missing) F()"), "Missing"),
            (spec("redis/a.go", "func F(x yaml.Node)"), "yaml"),
            (spec("other/a.go", "func F()"), "go.mod"),
            (spec("redis/a.go", "pub fn f()"), "func"),
        ] {
            let e = run(&t, &plan(json!([s]), json!([])))
                .unwrap_err()
                .to_string();
            assert!(e.contains(why), "{e}");
        }
        let two = json!([
            spec("redis/a.go", "func F()"),
            spec("redis/b.go", "func F(x int)")
        ]);
        assert!(run(&t, &plan(two, json!([]))).is_err());
    }

    #[test]
    fn a_new_program_gets_a_main_and_rust_entries_are_ignored() {
        let t = tree(&[MOD]);
        let p = plan(
            json!([
                spec("redis/cmd/server/main.go", "func serve() error"),
                spec("src/a.rs", "pub fn a()"),
            ]),
            json!([]),
        );
        let sp = run(&t, &p).unwrap();
        assert_eq!(sp.ops.len(), 1);
        assert!(sp.ops[0].content.starts_with("package main\n"));
        assert!(sp.ops[0].content.ends_with("\nfunc main() {}\n"));
    }
}
