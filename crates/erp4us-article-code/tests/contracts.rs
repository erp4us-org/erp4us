//! Every SKU in the published contracts follows the one rule in this crate.

use std::{fs, path::Path};

fn files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yaml" | "json")
        ) {
            out.push(path);
        }
    }
}

#[test]
fn contracts_use_the_article_code_rule() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../contracts");
    let mut paths = Vec::new();
    files(&root.join("openapi"), &mut paths);
    files(&root.join("schemas"), &mut paths);
    let mut offending = Vec::new();
    for path in paths {
        let text = fs::read_to_string(&path).unwrap();
        for (number, line) in text.lines().enumerate() {
            let lower = line.to_ascii_lowercase();
            let names_sku = lower.contains("sku\"") || lower.contains("sku:");
            let wrong_pattern =
                names_sku && line.contains("[A-Z0-9-]{") && !line.contains("[A-Z0-9-]{1,32}");
            let wrong_length = names_sku
                && line.contains("[^A-Z0-9-]")
                && !line.contains("\"maxLength\": 32")
                && !line.contains("\"maxLength\":32");
            if wrong_pattern || wrong_length {
                offending.push(format!("{}:{}", path.display(), number + 1));
            }
        }
    }
    assert!(offending.is_empty(), "SKU rule differs: {offending:#?}");
}
