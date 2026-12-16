//! Decisions (spec 2026-12-15 planner, section 5): code, not the model, decides whether an open
//! choice is asked, flagged or defaulted, and which intake questions a request leaves open.
//!
//! Everything here is a pure, deterministic heuristic: path shapes for [`classify_path`], the
//! spec 5 score for [`classify`], whole-word keywords plus plan structure for [`coverage_gaps`].

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::plan::{PlanDecision, PlanFile};

/// What a path is, for weighing a decision that touches it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Touch {
    Internal,
    Test,
    Docs,
    DependencyManifest,
    Security,
    PublicApi,
    Contract,
    Schema,
    Migration,
}

impl Touch {
    /// The spec 5 weight: Internal/Test/Docs 1, DependencyManifest/Security 2,
    /// PublicApi/Contract/Schema/Migration 3.
    pub fn weight(self) -> u32 {
        match self {
            Touch::Internal | Touch::Test | Touch::Docs => 1,
            Touch::DependencyManifest | Touch::Security => 2,
            Touch::PublicApi | Touch::Contract | Touch::Schema | Touch::Migration => 3,
        }
    }

    /// The serialized (camelCase) name, for reasons.
    fn name(self) -> &'static str {
        match self {
            Touch::Internal => "internal",
            Touch::Test => "test",
            Touch::Docs => "docs",
            Touch::DependencyManifest => "dependencyManifest",
            Touch::Security => "security",
            Touch::PublicApi => "publicApi",
            Touch::Contract => "contract",
            Touch::Schema => "schema",
            Touch::Migration => "migration",
        }
    }
}

const TEST_DIRS: &[&str] = &[
    "tests",
    "test",
    "__tests__",
    "__mocks__",
    "testdata",
    "test_data",
    "e2e",
];
const JS_EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];
const MANIFESTS: &[&str] = &[
    "cargo.toml",
    "cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "yarn.lock",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "bun.lock",
    "bun.lockb",
    "deno.json",
    "deno.jsonc",
    "deno.lock",
    "go.mod",
    "go.sum",
    "go.work",
    "go.work.sum",
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "pipfile",
    "pipfile.lock",
    "poetry.lock",
    "uv.lock",
    "pdm.lock",
];
const DOC_EXTS: &[&str] = &["md", "mdx", "rst", "adoc", "asciidoc", "txt"];
const DOC_NAMES: &[&str] = &[
    "readme",
    "license",
    "licence",
    "changelog",
    "notice",
    "authors",
    "contributing",
    "copying",
];
const DOC_DIRS: &[&str] = &["docs", "doc", "documentation"];
const MIGRATION_DIRS: &[&str] = &["migrations", "migration", "migrate", "alembic", "flyway"];
const SCHEMA_EXTS: &[&str] = &[
    "sql", "prisma", "proto", "graphql", "graphqls", "gql", "avsc", "thrift", "fbs", "capnp", "xsd",
];
const SECURITY_WORDS: &[&str] = &[
    "auth",
    "authn",
    "authz",
    "authentication",
    "authorization",
    "oauth",
    "oauth2",
    "oidc",
    "saml",
    "jwt",
    "login",
    "security",
    "crypto",
    "cryptography",
    "encrypt",
    "encryption",
    "secret",
    "secrets",
    "credential",
    "credentials",
    "password",
    "passwords",
    "permission",
    "permissions",
    "acl",
    "rbac",
    "csrf",
    "cors",
    "tls",
    "ssl",
    "cert",
    "certs",
    "sandbox",
    "keyring",
    "keychain",
    "vault",
];
const SECURITY_EXTS: &[&str] = &["pem", "key", "crt", "p12", "pfx", "jks"];
const API_DIRS: &[&str] = &["api", "apis", "include"];

/// Lowercased path segments with `\` read as `/`; empty and `.` segments dropped.
fn segments(path: &str) -> Vec<String> {
    path.trim()
        .replace('\\', "/")
        .to_lowercase()
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .map(str::to_owned)
        .collect()
}

/// Alphanumeric words of `s` (`auth-service` -> `auth`, `service`).
fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
}

/// Whether `path` (normalized) is a contract file or sits under a contract directory.
fn is_contract(path: &str, contracts: &[String]) -> bool {
    contracts.iter().any(|c| {
        let c = segments(c).join("/");
        !c.is_empty()
            && (path == c
                || path
                    .strip_prefix(c.as_str())
                    .is_some_and(|r| r.starts_with('/')))
    })
}

/// What `path` is. First match wins: an explicit contract, then tests, dependency manifests,
/// docs by name, migrations, schemas, security, public API, docs directories, else internal.
/// Matching is case-insensitive and accepts `\` separators.
pub fn classify_path(path: &str, contracts: &[String]) -> Touch {
    let segs = segments(path);
    let Some((file, dirs)) = segs.split_last() else {
        return Touch::Internal;
    };
    if is_contract(&segs.join("/"), contracts) {
        return Touch::Contract;
    }
    let file = file.as_str();
    let (base, ext) = match file.rsplit_once('.') {
        Some((b, e)) if !b.is_empty() => (b, e),
        _ => (file, ""),
    };
    let has_dir = |set: &[&str]| dirs.iter().any(|d| set.contains(&d.as_str()));
    let name_words: Vec<&str> = words(base).collect();
    let name_has = |set: &[&str]| name_words.iter().any(|w| set.contains(w));
    let path_has = |set: &[&str]| {
        name_has(set) || dirs.iter().flat_map(|d| words(d)).any(|w| set.contains(&w))
    };

    let js_test = JS_EXTS.contains(&ext)
        && file
            .split('.')
            .skip(1)
            .any(|part| part == "test" || part == "spec");
    let py_test = ext == "py"
        && (file.starts_with("test_") || base.ends_with("_test") || file == "conftest.py");
    let rs_test =
        ext == "rs" && (base == "tests" || base.ends_with("_test") || base.ends_with("_tests"));
    if has_dir(TEST_DIRS) || file.ends_with("_test.go") || js_test || py_test || rs_test {
        return Touch::Test;
    }

    let requirements_txt = (base.starts_with("requirements") && (ext == "txt" || ext == "in"))
        || (has_dir(&["requirements"]) && ext == "txt");
    if MANIFESTS.contains(&file) || requirements_txt {
        return Touch::DependencyManifest;
    }

    let doc_named = name_words.first().is_some_and(|w| DOC_NAMES.contains(w))
        && (ext.is_empty() || DOC_EXTS.contains(&ext));
    if DOC_EXTS.contains(&ext) || doc_named {
        return Touch::Docs;
    }

    if has_dir(MIGRATION_DIRS) || name_has(&["migration", "migrations"]) {
        return Touch::Migration;
    }

    if SCHEMA_EXTS.contains(&ext)
        || has_dir(&["schema", "schemas"])
        || file
            .split('.')
            .any(|part| part == "schema" || part == "schemas")
        || name_has(&["schema", "schemas"])
        || file == "models.py"
    {
        return Touch::Schema;
    }

    if file == ".env"
        || file.starts_with(".env.")
        || SECURITY_EXTS.contains(&ext)
        || path_has(SECURITY_WORDS)
    {
        return Touch::Security;
    }

    if !has_dir(&["internal"]) {
        let root_ish =
            dirs.is_empty() || matches!(dirs.last().map(String::as_str), Some("src" | "lib"));
        let package_init =
            file == "__init__.py" && (dirs.len() == 1 || (dirs.len() == 2 && dirs[0] == "src"));
        let declarations = [".d.ts", ".d.mts", ".d.cts"]
            .iter()
            .any(|s| file.ends_with(s))
            || ext == "pyi";
        if file == "lib.rs"
            || (root_ish && ((JS_EXTS.contains(&ext) && base == "index") || file == "mod.ts"))
            || package_init
            || declarations
            || name_has(&["openapi", "swagger"])
            || base == "api"
            || has_dir(API_DIRS)
        {
            return Touch::PublicApi;
        }
    }

    if has_dir(DOC_DIRS) {
        return Touch::Docs;
    }
    Touch::Internal
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Verdict {
    Ask,
    Flag,
    Default,
}

/// Who raises the decision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Asker {
    Planner,
    Worker,
    Headless,
}

pub struct ClarifyCtx<'a> {
    pub asker: Asker,
    pub contracts: &'a [String],
    pub criticality: &'a BTreeMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Classified {
    pub verdict: Verdict,
    pub touch: Touch,
    pub one_way: bool,
    pub score: f64,
    pub reason: String,
}

/// The blocked share used when a `blocks` key has no (finite) criticality, or there are none.
const UNKNOWN_SHARE: f64 = 0.5;
/// The planner asks at or above this score.
const ASK_AT: f64 = 1.0;

/// The spec 5 score and verdict:
/// `score = p_wrong × weight × (3 if one_way else 1) / (0.5 + blocked share)`, where the touch is
/// the heaviest of `touches`, one_way is `reversible == Some(false)` or weight 3, p_wrong is 0.5
/// without a (non-blank) default else 0.2, and the blocked share is the max criticality of the
/// `blocks` keys, each clamped to `[0, 1]` and 0.5 when unknown. The planner asks at score >= 1.0;
/// workers and headless runs never ask, and flag only one-way choices of weight >= 2.
pub fn classify(d: &PlanDecision, ctx: &ClarifyCtx<'_>) -> Classified {
    let touch = d
        .touches
        .iter()
        .map(|p| classify_path(p, ctx.contracts))
        .max_by_key(|t| (t.weight(), *t))
        .unwrap_or(Touch::Internal);
    let weight = touch.weight();
    let one_way = d.reversible == Some(false) || weight == 3;
    let has_default = d.default.as_deref().is_some_and(|s| !s.trim().is_empty());
    let p_wrong = if has_default { 0.2 } else { 0.5 };
    let share = if d.blocks.is_empty() {
        UNKNOWN_SHARE
    } else {
        d.blocks
            .iter()
            .map(|k| {
                ctx.criticality
                    .get(k)
                    .copied()
                    .filter(|c| c.is_finite())
                    .map_or(UNKNOWN_SHARE, |c| c.clamp(0.0, 1.0))
            })
            .fold(0.0, f64::max)
    };
    let score = p_wrong * f64::from(weight) * if one_way { 3.0 } else { 1.0 } / (0.5 + share);

    let facts = format!(
        "{} touch (weight {weight}), {}, {}, blocked share {share:.2}",
        touch.name(),
        if one_way { "one-way" } else { "two-way" },
        if has_default {
            "has a default"
        } else {
            "no default"
        },
    );
    let (verdict, reason) = match ctx.asker {
        Asker::Planner if score >= ASK_AT => (
            Verdict::Ask,
            format!("Score {score:.2} reaches {ASK_AT:.1} ({facts}), so the planner asks."),
        ),
        Asker::Planner => (
            Verdict::Default,
            format!("Score {score:.2} is under {ASK_AT:.1} ({facts}), so the default stands."),
        ),
        Asker::Worker | Asker::Headless if one_way && weight >= 2 => (
            Verdict::Flag,
            format!("A one-way choice of weight {weight} ({facts}) is flagged for the planner."),
        ),
        Asker::Worker | Asker::Headless => (
            Verdict::Default,
            format!(
                "Not a one-way choice of weight 2 or more ({facts}), so the worker proceeds with \
                 the default."
            ),
        ),
    };
    Classified {
        verdict,
        touch,
        one_way,
        score,
        reason,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Topic {
    Goal,
    Users,
    Interfaces,
    Data,
    NonGoals,
    Verify,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Question {
    pub id: String,
    pub text: String,
    pub default: Option<String>,
    pub topic: Option<Topic>,
}

/// A request of at least this many words states its goal well enough.
const GOAL_MIN_WORDS: usize = 8;
const GOAL_TERMS: &[&str] = &[
    "goal",
    "so that",
    "in order to",
    "purpose",
    "objective",
    "because",
    "we want",
    "i want",
    "need to",
    "needs to",
];
const USER_TERMS: &[&str] = &[
    "user",
    "customer",
    "admin",
    "administrator",
    "operator",
    "developer",
    "dev",
    "maintainer",
    "reviewer",
    "contributor",
    "client",
    "caller",
    "consumer",
    "stakeholder",
    "persona",
    "team",
    "people",
    "person",
    "human",
    "visitor",
    "member",
    "owner",
    "agent",
    "planner",
    "worker",
    "as a",
];
const INTERFACE_TERMS: &[&str] = &[
    "api",
    "endpoint",
    "cli",
    "command",
    "subcommand",
    "flag",
    "function",
    "method",
    "signature",
    "interface",
    "ui",
    "page",
    "screen",
    "button",
    "form",
    "route",
    "url",
    "http",
    "https",
    "rest",
    "graphql",
    "grpc",
    "rpc",
    "mcp",
    "sdk",
    "library",
    "hook",
    "webhook",
    "event",
    "response",
    "argument",
    "parameter",
    "returns",
];
const DATA_TERMS: &[&str] = &[
    "data",
    "database",
    "db",
    "table",
    "column",
    "row",
    "schema",
    "migration",
    "sql",
    "sqlite",
    "postgres",
    "postgresql",
    "mysql",
    "redis",
    "store",
    "storage",
    "persist",
    "persisted",
    "persistence",
    "file",
    "json",
    "csv",
    "yaml",
    "toml",
    "record",
    "field",
    "model",
    "cache",
    "entity",
    "format",
    "payload",
];
const NON_GOAL_TERMS: &[&str] = &[
    "non goal",
    "nongoal",
    "out of scope",
    "not in scope",
    "dont",
    "do not",
    "wont",
    "will not",
    "must not",
    "should not",
    "without",
    "exclude",
    "excluding",
    "except",
    "only",
    "never",
    "avoid",
    "no new",
];
const VERIFY_TERMS: &[&str] = &[
    "test",
    "tested",
    "testing",
    "verify",
    "verified",
    "verification",
    "acceptance",
    "criteria",
    "criterion",
    "assert",
    "benchmark",
    "bench",
    "ci",
    "check",
    "pass",
    "passes",
    "passing",
    "expect",
    "expected",
    "done when",
];

/// Request text as ` w1 w2 ... ` (lowercased, apostrophes dropped, other punctuation a space),
/// for whole-word and phrase matching.
struct Words(String);

impl Words {
    fn new(raw: &str) -> Self {
        let mut s = String::from(" ");
        let cleaned: String = raw
            .to_lowercase()
            .chars()
            .filter(|c| !matches!(c, '\'' | '\u{2019}'))
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect();
        for w in cleaned.split_whitespace() {
            s.push_str(w);
            s.push(' ');
        }
        Words(s)
    }

    fn count(&self) -> usize {
        self.0.split_whitespace().count()
    }

    /// Whether any term (a word or a phrase, also with a trailing `s`) occurs whole.
    fn any(&self, terms: &[&str]) -> bool {
        terms
            .iter()
            .any(|t| self.0.contains(&format!(" {t} ")) || self.0.contains(&format!(" {t}s ")))
    }
}

/// Code-shaped text: a `--flag`, a call `()`, a path `::` or a backtick.
fn has_code_marker(raw: &str) -> bool {
    raw.contains("()")
        || raw.contains("::")
        || raw.contains('`')
        || raw
            .match_indices("--")
            .any(|(i, _)| raw[i + 2..].starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// Coverage checklist over the request text and the (possibly empty) plan: which topics the
/// request and plan leave open, in [`Topic`] order.
///
/// Text (the request, the plan's request, requirements, constraints, task titles and
/// acceptance) covers a topic by whole-word keywords; plan structure covers topics outright:
/// requirements cover Goal and Verify, criteria cover Verify, `interfaces` cover Interfaces,
/// constraints cover NonGoals, a write scope on a schema or migration path covers Data.
pub fn coverage_gaps(request: &str, plan: Option<&PlanFile>) -> Vec<Topic> {
    let mut text = request.to_owned();
    let mut covered = BTreeSet::new();
    if let Some(p) = plan {
        let mut push = |s: &str| {
            text.push('\n');
            text.push_str(s);
        };
        if let Some(r) = &p.request {
            push(r);
        }
        for r in p.requirements.iter().flatten() {
            push(&r.text);
        }
        for c in p.constraints.iter().flatten() {
            push(c);
        }
        for t in &p.tasks {
            push(&t.title);
            push(&t.acceptance);
        }
        if p.requirements.as_ref().is_some_and(|r| !r.is_empty()) {
            covered.extend([Topic::Goal, Topic::Verify]);
        }
        if p.constraints.as_ref().is_some_and(|c| !c.is_empty()) {
            covered.insert(Topic::NonGoals);
        }
        for t in &p.tasks {
            if t.criteria.as_ref().is_some_and(|c| !c.is_empty()) {
                covered.insert(Topic::Verify);
            }
            let (consumes, produces) = t.interfaces();
            if !consumes.is_empty() || !produces.is_empty() {
                covered.insert(Topic::Interfaces);
            }
            if t.write_scope
                .iter()
                .any(|s| matches!(classify_path(s, &[]), Touch::Schema | Touch::Migration))
            {
                covered.insert(Topic::Data);
            }
        }
    }
    let words = Words::new(&text);
    if words.count() >= GOAL_MIN_WORDS || words.any(GOAL_TERMS) {
        covered.insert(Topic::Goal);
    }
    let by_terms = [
        (Topic::Users, USER_TERMS),
        (Topic::Interfaces, INTERFACE_TERMS),
        (Topic::Data, DATA_TERMS),
        (Topic::NonGoals, NON_GOAL_TERMS),
        (Topic::Verify, VERIFY_TERMS),
    ];
    for (topic, terms) in by_terms {
        if words.any(terms) {
            covered.insert(topic);
        }
    }
    if has_code_marker(&text) {
        covered.insert(Topic::Interfaces);
    }
    [
        Topic::Goal,
        Topic::Users,
        Topic::Interfaces,
        Topic::Data,
        Topic::NonGoals,
        Topic::Verify,
    ]
    .into_iter()
    .filter(|t| !covered.contains(t))
    .collect()
}

/// The intake question for an open topic: `(id, text, default)`.
fn gap_question(t: Topic) -> Question {
    let (id, text, default) = match t {
        Topic::Goal => (
            "gap-goal",
            "What problem does this solve, and what should be true when it is done?",
            None,
        ),
        Topic::Users => (
            "gap-users",
            "Who uses the result (end users, developers, operators, other services)?",
            Some("The project's existing users; no new audience."),
        ),
        Topic::Interfaces => (
            "gap-interfaces",
            "Which interfaces does it add or change (commands, API endpoints, functions, screens)?",
            Some("Follow the existing interfaces and conventions."),
        ),
        Topic::Data => (
            "gap-data",
            "What data does it read, write or persist, and in what format?",
            Some("No new persisted data."),
        ),
        Topic::NonGoals => (
            "gap-non-goals",
            "What is explicitly out of scope?",
            Some("Nothing beyond what the request names."),
        ),
        Topic::Verify => (
            "gap-verify",
            "How should the result be verified (tests, commands, acceptance checks)?",
            Some("The project's existing test, lint and build commands."),
        ),
    };
    Question {
        id: id.to_owned(),
        text: text.to_owned(),
        default: default.map(str::to_owned),
        topic: Some(t),
    }
}

/// At most `max` (5) questions: Ask-verdict decisions first (score descending, then id), then
/// gaps in the given order without repeats. Flag and Default decisions are not asked.
pub fn intake_questions(
    gaps: &[Topic],
    decisions: &[(PlanDecision, Classified)],
    max: usize,
) -> Vec<Question> {
    let mut asks: Vec<&(PlanDecision, Classified)> = decisions
        .iter()
        .filter(|(_, c)| c.verdict == Verdict::Ask)
        .collect();
    asks.sort_by(|a, b| {
        b.1.score
            .total_cmp(&a.1.score)
            .then_with(|| a.0.id.cmp(&b.0.id))
    });
    let mut out: Vec<Question> = asks
        .into_iter()
        .map(|(d, _)| Question {
            id: d.id.clone(),
            text: if d.options.is_empty() {
                d.question.clone()
            } else {
                format!("{} (options: {})", d.question, d.options.join(" | "))
            },
            default: d.default.clone(),
            topic: None,
        })
        .collect();
    let mut seen = BTreeSet::new();
    out.extend(
        gaps.iter()
            .filter(|t| seen.insert(**t))
            .map(|t| gap_question(*t)),
    );
    out.truncate(max);
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Depth {
    Fast,
    Full,
}

/// Fast lane: one module touched, no contract touched, estimated total under 60 minutes.
/// Zero modules counts as within one; a non-finite estimate is Full.
pub fn triage(modules_touched: u32, contracts_touched: u32, est_total_min: f64) -> Depth {
    if modules_touched <= 1 && contracts_touched == 0 && est_total_min < 60.0 {
        Depth::Fast
    } else {
        Depth::Full
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::parse_plan_file;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn weights_follow_spec() {
        let table = [
            (Touch::Internal, 1),
            (Touch::Test, 1),
            (Touch::Docs, 1),
            (Touch::DependencyManifest, 2),
            (Touch::Security, 2),
            (Touch::PublicApi, 3),
            (Touch::Contract, 3),
            (Touch::Schema, 3),
            (Touch::Migration, 3),
        ];
        for (t, w) in table {
            assert_eq!(t.weight(), w, "{t:?}");
            assert_eq!(serde_json::to_value(t).unwrap(), t.name(), "{t:?}");
        }
    }

    #[test]
    fn classify_path_heuristics() {
        use Touch::*;
        let table = [
            // Internal
            ("", Internal),
            ("crates/x/src/util.rs", Internal),
            ("src/author.rs", Internal),
            ("src/components/index.ts", Internal),
            ("mypkg/sub/__init__.py", Internal),
            ("internal/api/handler.go", Internal),
            ("pkg/store/store.go", Internal),
            // Test
            ("tests/plan.rs", Test),
            ("crates/x/tests/schema.rs", Test),
            ("crates/x/src/plan_tests.rs", Test),
            ("crates/x/src/tests.rs", Test),
            ("pkg/store/store_test.go", Test),
            ("pkg/x/testdata/in.json", Test),
            ("app/test_views.py", Test),
            ("app/views_test.py", Test),
            ("conftest.py", Test),
            ("src/app.test.tsx", Test),
            ("src/app.spec.ts", Test),
            ("src/__tests__/app.ts", Test),
            ("test/auth/login.js", Test),
            // DependencyManifest
            ("Cargo.toml", DependencyManifest),
            ("./crates/x/Cargo.toml", DependencyManifest),
            ("Cargo.lock", DependencyManifest),
            ("package.json", DependencyManifest),
            ("pnpm-lock.yaml", DependencyManifest),
            ("go.mod", DependencyManifest),
            ("go.sum", DependencyManifest),
            ("pyproject.toml", DependencyManifest),
            ("requirements.txt", DependencyManifest),
            ("requirements-dev.txt", DependencyManifest),
            ("requirements/base.txt", DependencyManifest),
            ("setup.py", DependencyManifest),
            // Docs
            ("README.md", Docs),
            ("SECURITY.md", Docs),
            ("docs/security.md", Docs),
            ("docs/migrations.rst", Docs),
            ("LICENSE", Docs),
            ("LICENSE-MIT", Docs),
            ("docs/diagram.svg", Docs),
            // Migration
            ("migrations/0001_init.sql", Migration),
            ("app/migrations/0002_auto.py", Migration),
            ("db/migrate/20240101_add_users.rb", Migration),
            ("prisma/migrations/2024/migration.sql", Migration),
            ("alembic/versions/abc.py", Migration),
            ("src/migration/1700-AddUser.ts", Migration),
            ("src/add_users_migration.go", Migration),
            // Schema
            ("src/db/schema.rs", Schema),
            ("src\\DB\\Schema.rs", Schema),
            ("prisma/schema.prisma", Schema),
            ("proto/user.proto", Schema),
            ("api/user.graphql", Schema),
            ("db/structure.sql", Schema),
            ("src/user.schema.json", Schema),
            ("schemas/user.json", Schema),
            ("shop/models.py", Schema),
            ("src/db/schema.ts", Schema),
            // Security
            ("src/auth/login.rs", Security),
            ("pkg/crypto/aes.go", Security),
            ("src/oauth_client.ts", Security),
            ("app/permissions.py", Security),
            ("src/auth-service/index.ts", Security),
            (".env", Security),
            (".env.local", Security),
            ("certs/server.pem", Security),
            // PublicApi
            ("crates/x/src/lib.rs", PublicApi),
            ("src/index.ts", PublicApi),
            ("index.js", PublicApi),
            ("packages/ui/src/index.tsx", PublicApi),
            ("mod.ts", PublicApi),
            ("types/index.d.ts", PublicApi),
            ("mypkg/__init__.py", PublicApi),
            ("src/mypkg/__init__.py", PublicApi),
            ("stubs/foo.pyi", PublicApi),
            ("api/v1/handler.go", PublicApi),
            ("include/foo.h", PublicApi),
            ("openapi.yaml", PublicApi),
            ("docs/swagger.json", PublicApi),
            ("src/api.ts", PublicApi),
        ];
        for (path, want) in table {
            assert_eq!(classify_path(path, &[]), want, "{path}");
        }
    }

    #[test]
    fn classify_path_contracts() {
        let table: [(&str, &[&str], Touch); 8] = [
            (
                "crates/x/src/api.rs",
                &["crates/x/src/api.rs"],
                Touch::Contract,
            ),
            (
                "crates\\x\\src\\API.rs",
                &["./crates/x/src/api.rs"],
                Touch::Contract,
            ),
            (
                "crates/x/src/proto/a.rs",
                &["crates/x/src/proto/"],
                Touch::Contract,
            ),
            (
                "crates/x/contracts/a.rs",
                &["crates/x/contracts"],
                Touch::Contract,
            ),
            (
                "crates/x/contracts_old/a.rs",
                &["crates/x/contracts"],
                Touch::Internal,
            ),
            ("tests/contract.rs", &["tests/contract.rs"], Touch::Contract),
            ("migrations/1.sql", &["migrations/1.sql"], Touch::Contract),
            ("src/util.rs", &["", "src/other.rs"], Touch::Internal),
        ];
        for (path, contracts, want) in table {
            assert_eq!(classify_path(path, &strings(contracts)), want, "{path}");
        }
    }

    struct Case {
        asker: Asker,
        touches: &'static [&'static str],
        default: Option<&'static str>,
        reversible: Option<bool>,
        blocks: &'static [&'static str],
        verdict: Verdict,
        touch: Touch,
        one_way: bool,
        score: f64,
    }

    #[test]
    fn classify_scores_and_verdicts() {
        use Asker::*;
        use Verdict::*;
        let crit: BTreeMap<String, f64> = [
            ("zero", 0.0),
            ("low", 0.1),
            ("half", 0.5),
            ("full", 1.0),
            ("over", 5.0),
            ("nan", f64::NAN),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        let contracts = strings(&["crates/x/src/wire.rs"]);
        let c =
            |asker, touches, default, reversible, blocks, verdict, touch, one_way, score| Case {
                asker,
                touches,
                default,
                reversible,
                blocks,
                verdict,
                touch,
                one_way,
                score,
            };
        let table = [
            // Planner: internal two-way with a default, no blocks (share 0.5): 0.2.
            c(
                Planner,
                &[],
                Some("a"),
                None,
                &[],
                Default,
                Touch::Internal,
                false,
                0.2,
            ),
            // Planner: migration is weight 3 so one-way; no default: 0.5*3*3/1 = 4.5.
            c(
                Planner,
                &["migrations/1.sql"],
                None,
                None,
                &[],
                Ask,
                Touch::Migration,
                true,
                4.5,
            ),
            // Planner: reversible false makes internal one-way; share 0: 0.5*1*3/0.5 = 3.
            c(
                Planner,
                &["src/a.rs"],
                None,
                Some(false),
                &["zero"],
                Ask,
                Touch::Internal,
                true,
                3.0,
            ),
            // Boundary: 0.5*2*1/(0.5+0.5) = 1.0 asks.
            c(
                Planner,
                &["src/auth.rs"],
                None,
                None,
                &["half"],
                Ask,
                Touch::Security,
                false,
                1.0,
            ),
            // Just under: 0.2*2/0.5 = 0.8.
            c(
                Planner,
                &["src/auth.rs"],
                Some("a"),
                None,
                &["zero"],
                Default,
                Touch::Security,
                false,
                0.8,
            ),
            // Contract via ctx; share is the max (1.0): 0.2*3*3/1.5 = 1.2.
            c(
                Planner,
                &["crates/x/src/wire.rs"],
                Some("a"),
                None,
                &["low", "full"],
                Ask,
                Touch::Contract,
                true,
                1.2,
            ),
            // Unknown key reads 0.5.
            c(
                Planner,
                &[],
                Some("a"),
                None,
                &["missing"],
                Default,
                Touch::Internal,
                false,
                0.2,
            ),
            // Known low plus unknown: max(0.1, 0.5) = 0.5.
            c(
                Planner,
                &[],
                None,
                None,
                &["low", "missing"],
                Default,
                Touch::Internal,
                false,
                0.5,
            ),
            // Only known low: 0.5/0.6.
            c(
                Planner,
                &[],
                None,
                None,
                &["low"],
                Default,
                Touch::Internal,
                false,
                0.5 / 0.6,
            ),
            // Over 1 clamps to 1; NaN reads unknown.
            c(
                Planner,
                &[],
                None,
                Some(false),
                &["over"],
                Ask,
                Touch::Internal,
                true,
                1.0,
            ),
            c(
                Planner,
                &[],
                None,
                Some(false),
                &["nan"],
                Ask,
                Touch::Internal,
                true,
                1.5,
            ),
            // Heaviest touch wins.
            c(
                Planner,
                &["README.md", "Cargo.toml", "src/x.rs"],
                Some("a"),
                Some(true),
                &[],
                Default,
                Touch::DependencyManifest,
                false,
                0.4,
            ),
            // Blank default is no default.
            c(
                Planner,
                &[],
                Some("  "),
                None,
                &[],
                Default,
                Touch::Internal,
                false,
                0.5,
            ),
            // Worker: high score but never Ask; one-way weight 3 flags.
            c(
                Worker,
                &["migrations/1.sql"],
                None,
                None,
                &[],
                Flag,
                Touch::Migration,
                true,
                4.5,
            ),
            // Worker: one-way but weight 1 defaults, whatever the score.
            c(
                Worker,
                &["src/a.rs"],
                None,
                Some(false),
                &["zero"],
                Default,
                Touch::Internal,
                true,
                3.0,
            ),
            // Headless: one-way weight 2 flags.
            c(
                Headless,
                &["src/auth.rs"],
                None,
                Some(false),
                &[],
                Flag,
                Touch::Security,
                true,
                3.0,
            ),
            // Headless: weight 2 but two-way (unknown) defaults.
            c(
                Headless,
                &["src/auth.rs"],
                None,
                None,
                &[],
                Default,
                Touch::Security,
                false,
                1.0,
            ),
            // Worker: weight 2, explicitly reversible, defaults.
            c(
                Worker,
                &["Cargo.toml"],
                None,
                Some(true),
                &[],
                Default,
                Touch::DependencyManifest,
                false,
                1.0,
            ),
            // Headless: public API (weight 3) flags even when marked reversible.
            c(
                Headless,
                &["src/lib.rs"],
                Some("a"),
                Some(true),
                &[],
                Flag,
                Touch::PublicApi,
                true,
                1.8,
            ),
        ];
        for (i, case) in table.iter().enumerate() {
            let d = PlanDecision {
                id: format!("D{i}"),
                question: "Which <one>?".into(),
                options: strings(&["a", "b"]),
                default: case.default.map(str::to_owned),
                touches: strings(case.touches),
                reversible: case.reversible,
                blocks: strings(case.blocks),
            };
            let ctx = ClarifyCtx {
                asker: case.asker,
                contracts: &contracts,
                criticality: &crit,
            };
            let got = classify(&d, &ctx);
            assert_eq!(got.verdict, case.verdict, "case {i}: {}", got.reason);
            assert_eq!(got.touch, case.touch, "case {i}");
            assert_eq!(got.one_way, case.one_way, "case {i}");
            assert!(
                (got.score - case.score).abs() < 1e-9,
                "case {i}: {}",
                got.score
            );
            assert!(
                got.reason.ends_with('.') && !got.reason.contains('\n'),
                "case {i}"
            );
            assert!(
                !got.reason.contains('<'),
                "case {i}: reason echoes untrusted text"
            );
        }
    }

    #[test]
    fn enums_serialize_as_spec() {
        assert_eq!(serde_json::to_value(Verdict::Ask).unwrap(), "ask");
        assert_eq!(serde_json::to_value(Asker::Headless).unwrap(), "headless");
        assert_eq!(serde_json::to_value(Topic::NonGoals).unwrap(), "nonGoals");
        assert_eq!(serde_json::to_value(Depth::Fast).unwrap(), "fast");
    }

    const ALL: [Topic; 6] = [
        Topic::Goal,
        Topic::Users,
        Topic::Interfaces,
        Topic::Data,
        Topic::NonGoals,
        Topic::Verify,
    ];

    #[test]
    fn coverage_gaps_from_request_text() {
        assert_eq!(coverage_gaps("", None), ALL);
        assert_eq!(coverage_gaps("   fix the bug ", None), ALL);
        let rich = "Add a `thrust decision ls` command so that planners can list open decisions \
                    stored in the SQLite database; out of scope: the UI. Done when the \
                    integration tests pass.";
        assert_eq!(coverage_gaps(rich, None), Vec::<Topic>::new());

        // (request, topic, covered)
        let table = [
            ("make it fast", Topic::Goal, false),
            ("speed up startup so that it is fast", Topic::Goal, true),
            ("one two three four five six seven eight", Topic::Goal, true),
            ("one two three four five six seven", Topic::Goal, false),
            ("The goal: faster", Topic::Goal, true),
            ("for our customers", Topic::Users, true),
            ("as a maintainer", Topic::Users, true),
            ("by the author", Topic::Users, false),
            ("add an endpoint", Topic::Interfaces, true),
            ("add a --verbose flag", Topic::Interfaces, true),
            ("add --verbose", Topic::Interfaces, true),
            ("call parse() first", Topic::Interfaces, true),
            ("use plan::check", Topic::Interfaces, true),
            ("make it informal", Topic::Interfaces, false),
            ("a - b", Topic::Interfaces, false),
            ("persist it in postgres", Topic::Data, true),
            ("read the config files", Topic::Data, true),
            ("make it profile", Topic::Data, false),
            ("do not touch the parser", Topic::NonGoals, true),
            ("don't touch the parser", Topic::NonGoals, true),
            ("Out of scope: the parser", Topic::NonGoals, true),
            ("touch the parser", Topic::NonGoals, false),
            ("all tests pass", Topic::Verify, true),
            ("verified by CI", Topic::Verify, true),
            ("contest", Topic::Verify, false),
        ];
        for (request, topic, covered) in table {
            let gaps = coverage_gaps(request, None);
            assert_eq!(
                !gaps.contains(&topic),
                covered,
                "{request:?} {topic:?}: {gaps:?}"
            );
        }
    }

    fn plan(extra: &str, task_extra: &str, scope: &str) -> PlanFile {
        let json = format!(
            r#"{{{extra} "tasks": [{{"key": "k", "title": "x", "acceptance": "x",
                "writeScope": ["{scope}"], "dependsOnKeys": [], "workflowId": "default"{task_extra}}}]}}"#
        );
        parse_plan_file(&json).unwrap()
    }

    #[test]
    fn coverage_gaps_from_plan_structure() {
        let bare = plan("", "", "src/a.rs");
        assert_eq!(coverage_gaps("", Some(&bare)), ALL);
        let table = [
            (
                plan(
                    r#""requirements": [{"id": "R1", "text": "x"}],"#,
                    "",
                    "src/a.rs",
                ),
                vec![Topic::Goal, Topic::Verify],
            ),
            (
                plan(
                    "",
                    r#", "criteria": [{"id": "c1", "text": "x", "test": "x"}]"#,
                    "src/a.rs",
                ),
                vec![Topic::Verify],
            ),
            (
                plan(
                    "",
                    r#", "interfaces": {"consumes": [], "produces": ["fn a()"]}"#,
                    "src/a.rs",
                ),
                vec![Topic::Interfaces],
            ),
            (
                plan(r#""constraints": ["x"],"#, "", "src/a.rs"),
                vec![Topic::NonGoals],
            ),
            (plan("", "", "migrations/1.sql"), vec![Topic::Data]),
            (plan("", "", "src/db/schema.rs"), vec![Topic::Data]),
            (
                plan(r#""request": "for operators","#, "", "src/a.rs"),
                vec![Topic::Users],
            ),
        ];
        for (p, covered) in table {
            let gaps = coverage_gaps("", Some(&p));
            let want: Vec<Topic> = ALL.into_iter().filter(|t| !covered.contains(t)).collect();
            assert_eq!(gaps, want, "{covered:?}");
        }
        // Empty lists cover nothing.
        let empty = plan(r#""requirements": [], "constraints": [],"#, "", "src/a.rs");
        assert_eq!(coverage_gaps("", Some(&empty)), ALL);
    }

    fn decision(id: &str, verdict: Verdict, score: f64) -> (PlanDecision, Classified) {
        (
            PlanDecision {
                id: id.to_owned(),
                question: format!("{id}?"),
                options: strings(&["a", "b"]),
                default: Some("a".into()),
                touches: vec![],
                reversible: None,
                blocks: vec![],
            },
            Classified {
                verdict,
                touch: Touch::Internal,
                one_way: false,
                score,
                reason: String::new(),
            },
        )
    }

    #[test]
    fn intake_questions_order_and_cap() {
        let decisions = [
            decision("D1", Verdict::Ask, 1.5),
            decision("D2", Verdict::Flag, 9.0),
            decision("D3", Verdict::Ask, 4.5),
            decision("D4", Verdict::Default, 9.0),
            decision("D0", Verdict::Ask, 1.5),
        ];
        let gaps = [Topic::Users, Topic::Goal, Topic::Users, Topic::Verify];
        let ids = |qs: &[Question]| qs.iter().map(|q| q.id.clone()).collect::<Vec<_>>();
        // (max, ids)
        let table: [(usize, &[&str]); 5] = [
            (0, &[]),
            (2, &["D3", "D0"]),
            (5, &["D3", "D0", "D1", "gap-users", "gap-goal"]),
            (
                6,
                &["D3", "D0", "D1", "gap-users", "gap-goal", "gap-verify"],
            ),
            (
                10,
                &["D3", "D0", "D1", "gap-users", "gap-goal", "gap-verify"],
            ),
        ];
        for (max, want) in table {
            assert_eq!(
                ids(&intake_questions(&gaps, &decisions, max)),
                strings(want),
                "{max}"
            );
        }
        let qs = intake_questions(&gaps, &decisions, 5);
        assert_eq!(qs[0].text, "D3? (options: a | b)");
        assert_eq!(qs[0].default.as_deref(), Some("a"));
        assert_eq!(qs[0].topic, None);
        assert_eq!(qs[3].topic, Some(Topic::Users));
        assert_eq!(qs[4].default, None, "the goal has no default");
        // Only gaps, and every topic has a question.
        let all = intake_questions(&ALL, &[], 6);
        assert_eq!(all.len(), 6);
        assert!(
            all.iter()
                .zip(ALL)
                .all(|(q, t)| q.topic == Some(t) && !q.text.is_empty())
        );
        // Without options the question is verbatim.
        let mut bare = decision("D9", Verdict::Ask, 2.0);
        bare.0.options.clear();
        assert_eq!(intake_questions(&[], &[bare], 5)[0].text, "D9?");
    }

    #[test]
    fn triage_thresholds() {
        let table = [
            (1, 0, 59.9, Depth::Fast),
            (0, 0, 10.0, Depth::Fast),
            (1, 0, 0.0, Depth::Fast),
            (2, 0, 10.0, Depth::Full),
            (1, 1, 10.0, Depth::Full),
            (1, 0, 60.0, Depth::Full),
            (1, 0, f64::NAN, Depth::Full),
            (1, 0, f64::INFINITY, Depth::Full),
        ];
        for (modules, contracts, est, want) in table {
            assert_eq!(
                triage(modules, contracts, est),
                want,
                "{modules} {contracts} {est}"
            );
        }
    }
}
