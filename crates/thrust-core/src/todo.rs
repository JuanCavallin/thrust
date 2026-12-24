//! The repository's TODO list (`TODO.md`, or the file `loop.todo` names): one `##` heading per
//! item. Work the person wrote down counts as asked for, but an item starts only once they
//! approved its exact text.

use crate::outcome::hash_hex;

pub const TODO_FILE: &str = "TODO.md";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub title: String,
    /// What stands under the heading, without the blank lines around it.
    pub body: String,
}

impl Item {
    /// The hash an approval is tied to: the title and the text under it. Line endings do not
    /// count, so a checkout with CRLF reads the same.
    pub fn hash(&self) -> String {
        hash_hex(format!("{}\n{}", self.title, self.body).as_bytes())
    }
}

/// The items of a TODO file, in its order. Headings inside a code fence are text, and of two
/// items with one title only the first counts.
pub fn items(text: &str) -> Vec<Item> {
    let mut found: Vec<Item> = Vec::new();
    let mut fence: Option<&str> = None;
    let mut open = false;
    for line in text.lines() {
        let line = line.trim_end();
        let start = line.trim_start();
        if let Some(mark) = ["```", "~~~"].into_iter().find(|m| start.starts_with(m)) {
            fence = match fence {
                None => Some(mark),
                Some(f) if f == mark => None,
                other => other,
            };
        } else if fence.is_none() {
            if let Some(title) = line.strip_prefix("## ") {
                let title = title.trim().trim_end_matches('#').trim();
                open = !title.is_empty() && !found.iter().any(|i| i.title == title);
                if open {
                    found.push(Item {
                        title: title.to_owned(),
                        body: String::new(),
                    });
                }
                continue;
            }
            if line.starts_with("# ") {
                open = false;
                continue;
            }
        }
        if let Some(item) = found.last_mut().filter(|_| open) {
            item.body.push_str(line);
            item.body.push('\n');
        }
    }
    for i in &mut found {
        i.body = i.body.trim_matches('\n').to_owned();
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_is_a_heading_and_what_stands_under_it() {
        let t = "# Plans\nintro\n\n## Faster gate\n\nCut the p95.\n### How\nMeasure.\n\n## Docs ##\n# Later\nnot part\n";
        let got = items(t);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].title, "Faster gate");
        assert_eq!(got[0].body, "Cut the p95.\n### How\nMeasure.");
        assert_eq!((got[1].title.as_str(), got[1].body.as_str()), ("Docs", ""));
    }

    #[test]
    fn an_edit_changes_the_hash_and_line_endings_do_not() {
        let a = items("## A\nbody\n");
        assert_eq!(a[0].hash(), items("## A\r\nbody\r\n")[0].hash());
        assert_ne!(a[0].hash(), items("## A\nbody, and more\n")[0].hash());
        assert_ne!(a[0].hash(), items("## B\nbody\n")[0].hash());
    }

    #[test]
    fn a_fence_and_a_second_item_of_the_same_name_make_no_item() {
        let got = items("## A\n```\n## not one\n```\n## A\nother\n");
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].body, "```\n## not one\n```");
    }
}
