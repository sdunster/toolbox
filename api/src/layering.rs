//! A test of what the domain code may depend on. A product's logic is called
//! by GraphQL (and later by MCP tools directly), so it must know about
//! neither: it takes an [`Actor`](crate::access::Actor) or a
//! [`Writer`](crate::access::Writer) and plain inputs, and returns rows.

use std::path::{Path, PathBuf};

/// Source directories that must not name `crate::graphql` or `async_graphql`.
/// Add a product's here once its logic has moved out of the resolvers.
const GRAPHQL_FREE: &[&str] = &["src/account", "src/finance", "src/household", "src/support"];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The 1-based lines of `source` that mention `graphql` outside a comment.
/// Any mention counts, however the import is grouped or aliased.
fn graphql_lines(source: &str) -> Vec<usize> {
    source
        .lines()
        .enumerate()
        .filter(|(_, line)| {
            let code = line.split("//").next().unwrap_or_default();
            code.contains("graphql")
        })
        .map(|(i, _)| i + 1)
        .collect()
}

#[test]
fn domain_code_does_not_depend_on_graphql() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut offences = Vec::new();
    for dir in GRAPHQL_FREE {
        let mut files = Vec::new();
        rust_files(&root.join(dir), &mut files);
        assert!(!files.is_empty(), "no source files in {dir}");
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            for line in graphql_lines(&source) {
                offences.push(format!("{}:{line}", file.display()));
            }
        }
    }
    assert!(
        offences.is_empty(),
        "domain code must not use GraphQL:\n{}",
        offences.join("\n")
    );
}

#[test]
fn the_scan_sees_imports_and_ignores_comments() {
    let source = "//! the graphql layer\nuse async_graphql::ID;\nuse crate::{db, graphql};\nlet x = 1; // graphql\n";
    assert_eq!(graphql_lines(source), vec![2, 3]);
}
