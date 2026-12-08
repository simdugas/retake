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
