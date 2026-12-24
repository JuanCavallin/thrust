//! The plan scaffold on Go (ADR 0002): a repo of two modules gets `panic` stubs and skipped
//! placeholder tests, and both modules build, vet and test on the landed commit; a signature
//! naming a type nothing declares fails the check and leaves the target. Skipped without `go`.

mod gitrepo;

use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};
use thrust_board::service::scaffold::markers;

use gitrepo::{Repo, commit_all, git, read, write};

fn have_go() -> bool {
    Command::new("go").arg("version").output().is_ok()
}

fn module_repo() -> Repo {
    let repo = Repo::new();
    for (rel, text) in [
        ("redis/go.mod", "module example.com/redis\n\ngo 1.21\n"),
        (
            "redis/main.go",
            "package main\n\nimport (\n\t\"fmt\"\n)\n\nfunc main() {\n\tfmt.Println()\n}\n",
        ),
        (
            "sqlengine/go.mod",
            "module example.com/sqlengine\n\ngo 1.21\n",
        ),
        (
            "sqlengine/db.go",
            "package sqlengine\n\n// DB holds the rows.\ntype DB struct{}\n",
        ),
    ] {
        write(&repo.root, rel, text);
    }
    commit_all(&repo.root, "two modules");
    repo
}

fn plan_file(repo: &Repo, extra_sig: Option<&str>) -> String {
    let fun = |name: &str, at: &str, sig: &str| json!({"kind": "fn", "name": name, "at": at, "sig": sig, "implementer": "core"});
    let mut spec = vec![
        json!({"kind": "type", "name": "Value", "at": "redis/resp/value.go",
               "sig": "type Value struct", "fields": [{"name": "Kind", "ty": "byte"}]}),
        json!({"kind": "trait", "name": "Store", "at": "redis/store/store.go",
               "sig": "type Store interface { Get(ctx context.Context, key string) (resp.Value, error) }"}),
        fun(
            "Parse",
            "redis/resp/parse.go",
            "func Parse(r *bufio.Reader) (Value, error)",
        ),
        fun("Serve", "redis/main.go", "func serve(w io.Writer) error"),
        fun(
            "Exec",
            "sqlengine/db.go",
            "func (d *DB) Exec(ctx context.Context, q string) (time.Duration, error)",
        ),
    ];
    if let Some(sig) = extra_sig {
        spec.push(fun("Extra", "sqlengine/extra.go", sig));
    }
    let plan = json!({"tasks": [{
        "key": "core", "title": "Core", "acceptance": "ok",
        "writeScope": ["redis/**", "sqlengine/**"], "dependsOnKeys": [], "workflowId": "w",
        "criteria": [
            {"id": "c1", "text": "parses", "test": "go test -C redis ./resp -run '^TestParse$'"},
            {"id": "c2", "text": "runs", "test": "cd sqlengine && go test . -run TestExec"},
        ],
        "interfaces": {"spec": spec},
    }]});
    let path = repo.dir.path().join("plan.json");
    std::fs::write(&path, plan.to_string()).unwrap();
    path.to_string_lossy().into_owned()
}

fn scaffold(repo: &Repo, plan: &str, write_it: bool) -> Value {
    let mut args = vec!["plan", "scaffold", plan, "--json"];
    if write_it {
        args.push("--write");
    }
    let out = Command::new(env!("CARGO_BIN_EXE_thrust"))
        .args(&args)
        .current_dir(&repo.root)
        .env("THRUST_BOARD_DB", repo.dir.path().join("board.sqlite"))
        // The fixture needs no module download.
        .env("GOPROXY", "off")
        .env("GOTOOLCHAIN", "local")
        .env("GOFLAGS", "")
        .env("GOWORK", "off")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{e}: {text}{}", String::from_utf8_lossy(&out.stderr)))
}

fn go(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("go")
        .args(args)
        .current_dir(dir)
        .env("GOPROXY", "off")
        .env("GOTOOLCHAIN", "local")
        .env("GOFLAGS", "")
        .env("GOWORK", "off")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "go {args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_two_module_go_repo_compiles_on_the_landed_scaffold() {
    if !have_go() {
        eprintln!("skipped: no `go` on PATH");
        return;
    }
    let repo = module_repo();
    let plan = plan_file(&repo, None);
    let v = scaffold(&repo, &plan, true);
    assert_eq!(v["status"], "landed", "{v}");
    assert_eq!(git(&repo.root, &["status", "--porcelain"]), "", "{v}");

    for module in ["redis", "sqlengine"] {
        let dir = repo.root.join(module);
        go(&dir, &["vet", "./..."]);
        let tests = go(&dir, &["test", "-v", "./..."]);
        assert!(tests.contains("thrust-scaffold:core:c"), "{tests}");
        assert!(tests.contains("SKIP"), "{tests}");
    }
    let db = read(&repo.root, "sqlengine/db.go");
    assert!(db.contains("// DB holds the rows."), "{db}");
    assert_eq!(db.matches("type DB").count(), 1, "{db}");
    assert!(db.contains("panic(\"not implemented: core\")"), "{db}");

    // `task done` sees the stubs and the placeholders.
    let left = markers(&repo.root, "core", &[]).unwrap();
    let mut got: Vec<String> = left.iter().map(|m| m.path.clone()).collect();
    got.sort();
    assert_eq!(
        got,
        [
            "redis/main.go",
            "redis/resp/core_scaffold_test.go",
            "redis/resp/parse.go",
            "sqlengine/core_scaffold_test.go",
            "sqlengine/db.go",
        ]
    );

    let head = repo.sha("main");
    let again = scaffold(&repo, &plan, true);
    assert_eq!(again["status"], "unchanged", "{again}");
    assert_eq!(repo.sha("main"), head);
    let preview = scaffold(&repo, &plan, false);
    assert_eq!(preview["status"], "empty", "{preview}");
}

#[test]
fn a_go_stub_that_does_not_compile_leaves_the_target() {
    if !have_go() {
        eprintln!("skipped: no `go` on PATH");
        return;
    }
    let repo = module_repo();
    let plan = plan_file(&repo, Some("func Extra() Undeclared"));
    let head = repo.sha("main");
    let v = scaffold(&repo, &plan, true);
    assert_eq!(v["status"], "failed", "{v}");
    assert_eq!(v["stage"], "check", "{v}");
    assert!(v["tail"].as_str().unwrap().contains("Undeclared"), "{v}");
    assert_eq!(repo.sha("main"), head);
    assert!(!repo.root.join("sqlengine/extra.go").exists());
}
