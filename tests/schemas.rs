use retake::schema;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn takes_under(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            takes_under(&path, out);
        } else if path.extension().is_some_and(|e| e == "take") {
            out.push(path);
        }
    }
}

#[test]
fn committed_example_takes_match_the_take_schema() {
    let mut takes = Vec::new();
    takes_under(&root().join("examples"), &mut takes);
    assert!(takes.len() >= 7, "{takes:?}");
    let validator = schema::take_record(1).unwrap();
    for take in &takes {
        let text = std::fs::read_to_string(take).unwrap();
        for (n, line) in text.lines().enumerate() {
            let value: Value = serde_json::from_str(line).unwrap();
            let found = schema::violations(validator, &value);
            assert!(found.is_empty(), "{}:{}: {found:?}", take.display(), n + 1);
        }
    }
}

#[test]
fn guide_toml_examples_match_the_toml_schema() {
    let mut pages: Vec<_> = std::fs::read_dir(root().join("docs/guide/src"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "md"))
        .collect();
    pages.sort();
    let mut blocks = Vec::new();
    let mut pages_with_toml = Vec::new();
    for page in &pages {
        let before = blocks.len();
        let mut current: Option<String> = None;
        for line in std::fs::read_to_string(page).unwrap().lines() {
            match (&mut current, line.trim_start()) {
                (None, "```toml") => current = Some(String::new()),
                (Some(block), "```") => {
                    blocks.push(std::mem::take(block));
                    current = None;
                }
                (Some(block), _) => {
                    block.push_str(line);
                    block.push('\n');
                }
                _ => {}
            }
        }
        if blocks.len() > before {
            pages_with_toml.push(page.clone());
        }
    }
    for page in ["configuration.md", "normalization.md", "redaction.md"] {
        assert!(
            pages_with_toml.iter().any(|p: &PathBuf| p.ends_with(page)),
            "{page} has no toml example: {pages_with_toml:?}"
        );
    }
    for block in &blocks {
        retake::config::Config::parse(block, None).unwrap();
        let table: toml::Table = toml::from_str(block).unwrap();
        let value = serde_json::to_value(table).unwrap();
        let found = schema::violations(schema::retake_toml(), &value);
        assert!(found.is_empty(), "{found:?}\n{block}");
    }
}

#[test]
fn schemas_are_draft_2020_12_with_site_ids() {
    for file in std::fs::read_dir(root().join("schema")).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let value: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let name = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            value["$schema"], "https://json-schema.org/draft/2020-12/schema",
            "{name}"
        );
        assert_eq!(
            value["$id"],
            format!("https://simdugas.github.io/retake/schema/{name}"),
            "{name}"
        );
        assert!(value["description"].is_string(), "{name}");
        jsonschema::draft202012::meta::validate(&value).unwrap();
    }
}
