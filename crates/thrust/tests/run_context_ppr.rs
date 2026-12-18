//! The worker prompt's graph neighbours: files outside the write scope ranked by personalized
//! rank over import and co-change edges, within a fixed budget, without the scope's own
//! definitions; switchable with `THRUST_CTX_OFF=ppr`. An eval over a fixture repo reports the
//! recall of out-of-scope files later tasks touched.

mod gitrepo;

use gitrepo::*;
use thrust_board::clock;
use thrust_board::runner::spawn::{self, PPR_CAP, Section, parse_ctx_off};
use thrust_board::service::{BoardMode, Service, archmap::ppr_slice};
use thrust_core::plan::PlanFile;
use thrust_store::{OpenMode, Store};

/// A repo where `src/main/app.ts` imports `src/dep/lib.ts`, `src/caller.ts` imports the app,
/// `src/far/x.ts` and `src/far/y.ts` only know each other, and `src/docs/notes.ts` changed with
/// the app in two commits.
fn repo() -> Repo {
    let repo = Repo::new();
    write(
        &repo.root,
        "src/dep/lib.ts",
        "export function helper(s: string): string {\n  return s.trim();\n}\nexport const LIMIT: number = 3;\n",
    );
    write(
        &repo.root,
        "src/main/app.ts",
        "import { helper } from \"../dep/lib\";\nexport function run(x: string): string {\n  return helper(x);\n}\n",
    );
    write(
        &repo.root,
        "src/caller.ts",
        "import { run } from \"./main/app\";\nexport const out = run(\"x\");\n",
    );
    write(
        &repo.root,
        "src/far/x.ts",
        "import { y } from \"./y\";\nexport const x = y;\n",
    );
    write(&repo.root, "src/far/y.ts", "export const y = 1;\n");
    write(&repo.root, "src/docs/notes.ts", "export const notes = 0;\n");
    commit_all(&repo.root, "code");
    for n in 1..=2 {
        write(
            &repo.root,
            "src/main/app.ts",
            &format!(
                "import {{ helper }} from \"../dep/lib\";\nexport function run(x: string): string {{\n  return helper(x) + {n};\n}}\n"
            ),
        );
        write(
            &repo.root,
            "src/docs/notes.ts",
            &format!("export const notes = {n};\n"),
        );
        commit_all(&repo.root, "together");
    }
    repo
}

fn board(repo: &Repo, store: &Store) -> String {
    let svc = Service::new(store, repo.id().fold_case);
    let plan = PlanFile {
        request: None,
        verify: None,
        workspace: None,
        requirements: None,
        constraints: None,
        decisions: None,
        tasks: vec![task_planned("main", "src/main/**")],
    };
    let id = svc
        .create_board(
            &repo.id(),
            &plan,
            Some("B"),
            "plan.json",
            BoardMode::Shared,
            None,
            Some("planner"),
        )
        .unwrap()
        .board
        .id;
    svc.start(&id).unwrap();
    id
}

fn section(v: &[(Section, String)], s: Section) -> String {
    v.iter()
        .find(|(x, _)| *x == s)
        .map(|(_, t)| t.clone())
        .unwrap_or_default()
}

/// C2: the block is in the prompt, within its cap, lists the neighbours, never the scope's own
/// files or exports, and is left out by the switch.
#[test]
fn the_worker_prompt_carries_the_graph_neighbours() {
    let repo = repo();
    let mut store = Store::open(&repo.dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
    clock::install(&mut store);
    let board = board(&repo, &store);
    let svc = Service::new(&store, repo.id().fold_case);
    let task = svc
        .show(&board)
        .unwrap()
        .tasks
        .into_iter()
        .find(|t| t.key == "main")
        .unwrap();
    let all = spawn::worker_sections(&svc, &task, &repo.root, &[]);
    let ppr = section(&all, Section::Ppr);
    assert!(ppr.starts_with("## Near your scope"), "{ppr}");
    assert!(ppr.chars().count() <= PPR_CAP);
    assert!(ppr.contains("<untrusted-board-content>"), "{ppr}");
    assert!(
        ppr.contains("- src/dep/lib.ts (imported by src/main/app.ts); exports: helper, LIMIT"),
        "{ppr}"
    );
    assert!(
        ppr.contains("- src/caller.ts (imports src/main/app.ts)"),
        "{ppr}"
    );
    assert!(ppr.contains("src/docs/notes.ts (co-change 3)"), "{ppr}");
    assert!(
        !ppr.contains("- src/main/"),
        "scope files are seeds, not entries: {ppr}"
    );
    assert!(!ppr.contains("exports: run"), "{ppr}");
    assert!(!ppr.contains("src/far/"), "unrelated files stay out: {ppr}");

    // The prompt carries it after the scope slice, and the manifest names it.
    let built = spawn::build_prompt(
        &task,
        &repo.root,
        "s1",
        std::path::Path::new("thrust"),
        "",
        &all,
        &[],
    )
    .unwrap();
    let slice_at = built
        .text
        .find("## Your scope in the architecture map")
        .unwrap();
    let ppr_at = built.text.find("## Near your scope").unwrap();
    assert!(slice_at < ppr_at);
    assert!(built.manifest.sections.iter().any(|e| e.name == "ppr"));

    // THRUST_CTX_OFF=ppr: not built, recorded as off.
    let (off, unknown) = parse_ctx_off("ppr");
    assert_eq!(
        (off.as_slice(), unknown.len()),
        ([Section::Ppr].as_slice(), 0)
    );
    let without = spawn::worker_sections(&svc, &task, &repo.root, &off);
    assert!(section(&without, Section::Ppr).is_empty());
    assert!(!section(&without, Section::ArchmapSlice).is_empty());
    let built = spawn::build_prompt(
        &task,
        &repo.root,
        "s1",
        std::path::Path::new("thrust"),
        "",
        &without,
        &off,
    )
    .unwrap();
    assert!(!built.text.contains("## Near your scope"));
    assert_eq!(built.manifest.off, ["ppr"]);
}

/// The slice keeps to its budget: entries stop at a line boundary.
#[test]
fn the_slice_fits_its_budget() {
    let repo = repo();
    let store = Store::open(&repo.dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
    let svc = Service::new(&store, false);
    let map = svc.arch_map(&repo.root, true).unwrap();
    let scope = vec!["src/main/**".to_owned()];
    let full = ppr_slice(&map, &scope, false, 10_000);
    assert!(full.len() >= 3, "{full:?}");
    let first = full[0].chars().count() + 1;
    let one = ppr_slice(&map, &scope, false, first);
    assert_eq!(one, full[..1]);
    assert!(ppr_slice(&map, &scope, false, 3).is_empty());
    assert!(ppr_slice(&map, &["nothing/**".to_owned()], false, 10_000).is_empty());
}

/// The eval: for tasks over the fixture repo, the share of the out-of-scope files each later
/// touched that the slice listed. Printed for comparison across changes; a floor guards it.
#[test]
fn eval_recall_of_files_later_tasks_touched() {
    let repo = repo();
    let store = Store::open(&repo.dir.path().join("b.sqlite"), OpenMode::ReadWrite).unwrap();
    let svc = Service::new(&store, false);
    let map = svc.arch_map(&repo.root, true).unwrap();
    // (scope, out-of-scope files the task's landing also changed)
    let cases: [(&str, &[&str]); 3] = [
        ("src/main/**", &["src/dep/lib.ts", "src/docs/notes.ts"]),
        ("src/dep/**", &["src/main/app.ts"]),
        ("src/caller.ts", &["src/main/app.ts", "src/dep/lib.ts"]),
    ];
    let (mut hit, mut total) = (0, 0);
    for (scope, touched) in cases {
        let lines = ppr_slice(&map, &[scope.to_owned()], false, 3_000);
        for t in touched {
            total += 1;
            if lines.iter().any(|l| l.starts_with(&format!("- {t} "))) {
                hit += 1;
            }
        }
    }
    let recall = hit as f64 / total as f64;
    println!("ppr eval: recall {hit}/{total} = {recall:.2}");
    assert!(recall >= 0.8, "recall {recall:.2}");
}
