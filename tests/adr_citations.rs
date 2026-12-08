use regex::Regex;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

fn adr(number: &str) -> Option<String> {
    std::fs::read_dir(root().join("docs/adr"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&format!("{number}-")))
        })
        .map(|p| std::fs::read_to_string(p).unwrap())
}

fn has_item(adr: &str, item: &str) -> bool {
    adr.lines()
        .any(|l| l.trim_start().starts_with(&format!("{item}. ")))
}

#[test]
fn every_adr_item_cited_in_the_code_exists() {
    let citation =
        Regex::new(r"ADR (\d{4})(?: items? (\d+[a-z]?)(?:\s*(?:–|-|and)\s*(\d+[a-z]?))?)?")
            .unwrap();
    let mut files = Vec::new();
    for dir in ["src", "tests", "examples"] {
        rust_files(&root().join(dir), &mut files);
    }
    let mut wrong = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            for c in citation.captures_iter(line) {
                let at = format!("{}:{}: {}", file.display(), n + 1, &c[0]);
                let Some(adr) = adr(&c[1]) else {
                    wrong.push(format!("{at}: no such ADR"));
                    continue;
                };
                for item in [c.get(2), c.get(3)].into_iter().flatten() {
                    if !has_item(&adr, item.as_str()) {
                        wrong.push(format!("{at}: no item {}", item.as_str()));
                    }
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn markdown_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            markdown_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
}

/// The first cell of every table row in the decision log and in `docs/adr/decisions/`
/// (ADR 0016 item 6), split at `/` (a row such as `F3/Q5` answers both).
fn decision_rows() -> Vec<String> {
    let mut files = vec![root().join("docs/adr/decision-log.md")];
    markdown_files(&root().join("docs/adr/decisions"), &mut files);
    let mut rows = Vec::new();
    for file in files {
        for line in std::fs::read_to_string(file).unwrap().lines() {
            if let Some(cell) = line.strip_prefix('|').and_then(|l| l.split('|').next()) {
                rows.extend(cell.split('/').map(|id| id.trim().to_string()));
            }
        }
    }
    rows
}

#[test]
fn every_decision_log_row_cited_exists() {
    let citation =
        Regex::new(r"decision[- ]log(?: row)? ([A-Z][A-Z0-9]*(?:-[A-Z0-9]+)?)\b").unwrap();
    let rows = decision_rows();
    let mut files = Vec::new();
    for dir in ["src", "tests", "examples"] {
        rust_files(&root().join(dir), &mut files);
    }
    markdown_files(&root().join("docs/adr"), &mut files);
    let mut wrong = Vec::new();
    let mut cited = 0;
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            for c in citation.captures_iter(line) {
                cited += 1;
                if !rows.iter().any(|r| r == &c[1]) {
                    wrong.push(format!(
                        "{}:{}: {}: no such row",
                        file.display(),
                        n + 1,
                        &c[0]
                    ));
                }
            }
        }
    }
    assert!(
        cited > 0,
        "no decision log citation found; is the pattern still right?"
    );
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
