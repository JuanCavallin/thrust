//! `thrust stats export [--out <file>] [--json]`: the repo's anonymized outcomes (every repo's
//! outside a repository) as one JSON document. Without `--out` the document goes to stdout;
//! with it, the file is written and a one-line summary printed. It never uses the network and
//! never creates the board DB.

use crate::cli::*;

impl Cx {
    pub(in crate::cli) fn stats_export(&self, e: &Emit) -> Out {
        if !db_path().exists() {
            return Err(board_err(
                Code::NotFound,
                "no board database: nothing to export",
            ));
        }
        let repo = self.repo_key()?;
        let x = self.svc()?.stats_export(repo.as_deref())?;
        let Some(out) = self.a.nonempty("out") else {
            // The export is JSON whether or not --json was given.
            return Emit { json: true }.ok(&x, String::new);
        };
        let path = resolve(&self.cwd, out);
        let text = serde_json::to_string_pretty(&x).unwrap_or_default() + "\n";
        std::fs::write(&path, text).map_err(|err| {
            board_err(
                Code::Invalid,
                format!("cannot write {}: {err}", path.display()),
            )
        })?;
        let summary = json!({
            "written": path.display().to_string(),
            "tasks": x.general.tasks,
        });
        e.ok(&summary, || {
            format!(
                "wrote {}: {} task outcomes, anonymized",
                path.display(),
                x.general.tasks
            )
        })
    }
}
