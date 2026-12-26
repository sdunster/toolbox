//! Tests of what the code may depend on: which domain code knows of GraphQL
//! (none), and which product's GraphQL code names another product's (a listed few).
//!
//! A product's logic is called by GraphQL and by MCP tools directly, so it must know about
//! neither: it takes an [`Actor`](crate::access::Actor) or a
//! [`Writer`](crate::access::Writer) and plain inputs, and returns rows.

use std::path::{Path, PathBuf};

/// Source directories and files that must not name `crate::graphql` or `async_graphql`.
/// Add a product's here once its logic has moved out of the resolvers, and its
/// MCP tools' once they call it directly.
const GRAPHQL_FREE: &[&str] = &[
    "src/account",
    "src/finance",
    "src/household",
    "src/mcp/finance",
    "src/mcp/household/inputs.rs",
    "src/mcp/household/portfolio.rs",
    "src/mcp/household/provisional.rs",
    "src/mcp/household/purchase.rs",
    "src/mcp/household/receipts.rs",
    "src/mcp/household/views.rs",
    "src/mcp/tickets.rs",
    "src/mcp/whoami.rs",
    "src/support",
];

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
    for path in GRAPHQL_FREE {
        let mut files = Vec::new();
        if path.ends_with(".rs") {
            files.push(root.join(path));
        } else {
            rust_files(&root.join(path), &mut files);
        }
        assert!(!files.is_empty(), "no source files in {path}");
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

/// The products, each a directory of `src/graphql`.
const PRODUCTS: &[&str] = &["account", "finance", "household", "support"];

/// Every reference from one product's GraphQL directory into another's: who
/// raised a ticket or logged an expense is a `User`. Think twice before adding to
/// it — a type several products need can be a file of `src/graphql` itself.
const CROSS_PRODUCT: &[(&str, &str)] = &[
    ("finance", "account::users::User"),
    ("support", "account::users::User"),
];

/// The files of `src/graphql` itself that put products together. Any other one
/// is used by all of them and must name none.
const JOINS_PRODUCTS: &[&str] = &["instance.rs", "mod.rs", "roots.rs"];

/// The paths in `source`, comments aside, that go through `graphql::` or
/// `super::` to one of `products`, from the product's name on. A grouped import
/// (`graphql::{account::…}`) is one reference, starting with its `{`, so it
/// matches nothing in [`CROSS_PRODUCT`]: write such an import out.
fn product_references(source: &str, products: &[&str]) -> Vec<String> {
    let code: String = source
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default())
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    let mut found = Vec::new();
    for prefix in ["graphql::", "super::"] {
        for (at, _) in code.match_indices(prefix) {
            let path = &code[at + prefix.len()..];
            let end = if path.starts_with('{') {
                path.find(';').unwrap_or(path.len())
            } else {
                path.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':'))
                    .unwrap_or(path.len())
            };
            let path = &path[..end];
            let names_one = path
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .take(if path.starts_with('{') { usize::MAX } else { 1 })
                .any(|word| products.contains(&word));
            if names_one {
                found.push(path.to_string());
            }
        }
    }
    found
}

#[test]
fn a_products_graphql_names_no_other_products() {
    let graphql = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/graphql");
    let mut seen = std::collections::BTreeSet::new();
    for product in PRODUCTS {
        let others: Vec<&str> = PRODUCTS.iter().copied().filter(|p| p != product).collect();
        let mut files = Vec::new();
        rust_files(&graphql.join(product), &mut files);
        assert!(!files.is_empty(), "no source files for {product}");
        for file in files {
            let source = std::fs::read_to_string(&file).unwrap();
            for path in product_references(&source, &others) {
                assert!(
                    CROSS_PRODUCT.contains(&(*product, path.as_str())),
                    "{} uses another product's GraphQL: {path}",
                    file.display()
                );
                seen.insert((*product, path));
            }
        }
    }
    for (product, path) in CROSS_PRODUCT {
        assert!(
            seen.contains(&(*product, path.to_string())),
            "{product} no longer uses {path}: take it off CROSS_PRODUCT"
        );
    }
}

#[test]
fn shared_graphql_files_name_no_product() {
    let graphql = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/graphql");
    for entry in std::fs::read_dir(graphql).unwrap() {
        let file = entry.unwrap().path();
        let name = file.file_name().unwrap().to_str().unwrap();
        if file.is_dir() {
            assert!(PRODUCTS.contains(&name), "{name} isn't a product");
        } else if !JOINS_PRODUCTS.contains(&name) {
            let source = std::fs::read_to_string(&file).unwrap();
            assert_eq!(
                product_references(&source, PRODUCTS),
                Vec::<String>::new(),
                "{name} is shared by every product"
            );
        }
    }
}

#[test]
fn the_product_scan_sees_every_way_of_naming_one() {
    let source = "use crate::graphql::account::users::User;\n\
                  use crate::graphql::{auth, finance::items::BillableItem};\n\
                  use super::super::support::tickets::Ticket;\n\
                  use super::finance_like::X; // graphql::finance::x\n\
                  use crate::finance::service::items;\n";
    let mut found = product_references(source, PRODUCTS);
    found.sort();
    assert_eq!(
        found,
        vec![
            "account::users::User",
            "support::tickets::Ticket",
            "{auth, finance::items::BillableItem}",
        ]
    );
}

#[test]
fn the_scan_sees_imports_and_ignores_comments() {
    let source = "//! the graphql layer\nuse async_graphql::ID;\nuse crate::{db, graphql};\nlet x = 1; // graphql\n";
    assert_eq!(graphql_lines(source), vec![2, 3]);
}
