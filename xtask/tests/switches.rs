//! `switches.toml` registry check (issue #870).
//!
//! Collects every `DARNER_[A-Z0-9_]+` string in `crates/` and `apps/` `*.rs` files (comment-only
//! lines skipped) and compares it with the rows of `switches.toml` at the repository root.
//!
//! Fails on: (a) a name in code with no row, (b) a row with no code that is not `retired`,
//! (c) a non-legacy row with a missing field or a value outside the allowed sets.
//!
//! The seed (`seed_switches_toml`, ignored) rewrites the file from the code:
//! `DARNER_SEED_SWITCHES_TOML=1 cargo test -p xtask --test switches seed_switches_toml -- --ignored`

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const TYPES: &[&str] = &["bool", "int", "string", "enum"];
const CATEGORIES: &[&str] = &["rollout", "workaround", "diagnostic", "tuning", "test"];
const REQUIRED: &[&str] = &["type", "default", "help", "category", "owner"];

/// Where a name was seen.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Usage {
    test: bool,
    other: bool,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask has a parent").to_path_buf()
}

/// Drops string and char literal contents so braces inside them do not count.
fn strip_literals(line: &str) -> String {
    let mut out = String::new();
    let mut in_str = false;
    let mut prev = ' ';
    for c in line.chars() {
        if c == '"' && prev != '\\' {
            in_str = !in_str;
        } else if !in_str && c != '\'' {
            out.push(c);
        }
        prev = c;
    }
    out
}

/// All `DARNER_[A-Z0-9_]+` names on one line (no boundary check, like the issue's grep).
fn names_in_line(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = line;
    while let Some(at) = rest.find("DARNER_") {
        let tail = &rest[at..];
        let end = tail.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'));
        let name = &tail[..end.unwrap_or(tail.len())];
        if name.len() > "DARNER_".len() {
            found.push(name.to_string());
        }
        rest = &tail["DARNER_".len()..];
    }
    found
}

/// Names in one source file, each with whether that occurrence is test code.
/// Comment-only lines (`//`, `///`, `//!`) are skipped; `#[cfg(test)]` items count as test code.
fn scan_source(text: &str, test_file: bool) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut pending = false; // saw `#[cfg(test)]`, item not opened yet
    let mut depth = 0i32; // brace depth inside a cfg(test) item
    for line in text.lines() {
        let trimmed = line.trim_start();
        let is_comment = trimmed.starts_with("//");
        let code = strip_literals(line);
        let mut in_test = test_file || pending || depth > 0;
        if !is_comment {
            if trimmed.starts_with("#[cfg(test)]") {
                pending = true;
                in_test = true;
            }
            if pending && !trimmed.starts_with("#[") {
                let opens = code.matches('{').count() as i32;
                let closes = code.matches('}').count() as i32;
                if opens > 0 {
                    depth = opens - closes;
                    pending = false;
                } else if code.trim_end().ends_with(';') {
                    pending = false;
                }
            } else if depth > 0 {
                depth += code.matches('{').count() as i32 - code.matches('}').count() as i32;
            }
            for name in names_in_line(line) {
                out.push((name, in_test));
            }
        }
    }
    out
}

fn is_test_file(path: &Path) -> bool {
    let in_tests_dir = path.components().any(|c| matches!(c.as_os_str().to_str(), Some("tests" | "benches")));
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    in_tests_dir || stem == "tests" || stem.starts_with("test_") || stem.ends_with("_test") || stem.ends_with("_tests")
}

fn collect(root: &Path) -> BTreeMap<String, Usage> {
    let mut names: BTreeMap<String, Usage> = BTreeMap::new();
    for dir in ["crates", "apps"] {
        let walk = walkdir::WalkDir::new(root.join(dir)).sort_by_file_name();
        for entry in walk.into_iter().filter_map(Result::ok) {
            let path = entry.path();
            if !entry.file_type().is_file() || path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            // Skip build output that may sit under a crate directory.
            if path.components().any(|c| c.as_os_str() == "target") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(path) else { continue };
            let rel = path.strip_prefix(root).unwrap_or(path);
            for (name, in_test) in scan_source(&text, is_test_file(rel)) {
                let usage = names.entry(name).or_default();
                if in_test {
                    usage.test = true;
                } else {
                    usage.other = true;
                }
            }
        }
    }
    names
}

const HEADER: &str = r##"# switches.toml: every DARNER_* switch, declared once (issue #870).
#
# xtask/tests/switches.rs fails when the Rust code (crates/, apps/) contains a DARNER_ name that
# has no row here, or when a row has no code and is not `retired`. Scripts, tools/ and notes are
# not scanned. It does not matter how the code reads the name.
#
# One table per name:
#
#   [DARNER_EXAMPLE]
#   type     = "bool"        # bool | int | string | enum
#   default  = "off"         # what the code does when it is unset
#   help     = "One line, plain words."
#   category = "rollout"     # rollout | workaround | diagnostic | tuning | test
#   owner    = "#123"        # the PR or issue that added it
#   legacy   = true          # every name that existed when this file was seeded
#   retired  = true          # keep the row although no code reads the name any more
#   prefix   = true          # the key ends in `_`; every name starting with it is declared
#
# Rules:
# - NEW ROWS GO AT THE END of the file, not in sorted order, so two PRs do not touch the same lines.
# - A row without `legacy = true` needs type, default, help, category and owner, with values from
#   the sets above. Legacy rows may leave help and category blank; `test` is filled in for names
#   used only in test code.
# - `retired = true` keeps a row whose code is gone (deleting a dead switch stays visible).
# - Names built from a prefix (key ending in `_`) are prefix rows: `prefix = true`. A code name
#   that starts with a prefix row is declared by it.
"##;

fn render(names: &BTreeMap<String, Usage>) -> String {
    let mut out = String::from(HEADER);
    for (name, usage) in names {
        let category = if usage.test && !usage.other { "test" } else { "" };
        let _ = write!(out, "\n[{name}]\nlegacy = true\nhelp = \"\"\ncategory = \"{category}\"\n");
        if name.ends_with('_') {
            out.push_str("prefix = true\n");
        }
    }
    out
}

/// Regenerates `switches.toml` from the code. Run once; later rows are added by hand at the end.
#[test]
#[ignore = "writes switches.toml; set DARNER_SEED_SWITCHES_TOML=1"]
fn seed_switches_toml() {
    if std::env::var_os("DARNER_SEED_SWITCHES_TOML").is_none() {
        eprintln!("DARNER_SEED_SWITCHES_TOML not set; nothing written");
        return;
    }
    let root = repo_root();
    std::fs::write(root.join("switches.toml"), render(&collect(&root))).expect("write switches.toml");
}

/// Problems found by comparing code names with the registry; empty when all is well.
fn check(code: &BTreeMap<String, Usage>, table: &toml::Table) -> (Vec<String>, Vec<String>, Vec<String>) {
    let prefixes: Vec<&str> = table
        .iter()
        .filter(|(k, v)| k.ends_with('_') && v.get("prefix").and_then(|p| p.as_bool()) == Some(true))
        .map(|(k, _)| k.as_str())
        .collect();
    let declared = |name: &str| {
        table.contains_key(name) || prefixes.iter().any(|p| name.len() > p.len() && name.starts_with(p))
    };
    let undeclared: Vec<String> = code.keys().filter(|n| !declared(n)).cloned().collect();

    let used: BTreeSet<&str> = code.keys().map(String::as_str).collect();
    let mut unused = Vec::new();
    let mut malformed = Vec::new();
    for (name, row) in table {
        let Some(row) = row.as_table() else {
            malformed.push(format!("{name}: not a table"));
            continue;
        };
        let flag = |k: &str| row.get(k).and_then(|v| v.as_bool()) == Some(true);
        if !used.contains(name.as_str()) && !flag("retired") {
            unused.push(name.clone());
        }
        let text = |k: &str| row.get(k).and_then(|v| v.as_str()).unwrap_or("");
        let cat = text("category");
        if !cat.is_empty() && !CATEGORIES.contains(&cat) {
            malformed.push(format!("{name}: category \"{cat}\" is not one of {CATEGORIES:?}"));
        }
        let ty = row.get("type").and_then(|v| v.as_str());
        if ty.is_some_and(|ty| !TYPES.contains(&ty)) {
            malformed.push(format!("{name}: type \"{}\" is not one of {TYPES:?}", ty.unwrap_or("")));
        }
        if name.ends_with('_') != flag("prefix") {
            malformed.push(format!("{name}: a key ending in `_` needs `prefix = true`, and only such keys may set it"));
        }
        if !flag("legacy") {
            for field in REQUIRED {
                let present = match row.get(*field) {
                    None => false,
                    Some(v) => v.as_str().is_none_or(|s| !s.trim().is_empty()),
                };
                if !present {
                    malformed.push(format!("{name}: new rows need `{field}` (not legacy)"));
                }
            }
        }
    }
    (undeclared, unused, malformed)
}

#[test]
fn every_darner_name_has_a_row() {
    let root = repo_root();
    let text = std::fs::read_to_string(root.join("switches.toml")).expect("switches.toml at the repo root");
    let table: toml::Table = text.parse().expect("switches.toml is valid TOML");
    let (undeclared, unused, malformed) = check(&collect(&root), &table);

    let mut msg = String::new();
    if !undeclared.is_empty() {
        let _ = write!(
            msg,
            "\n(a) names in code with no row in switches.toml (add a row at the END of the file with \
             type, default, help, category, owner):\n  {}\n",
            undeclared.join("\n  ")
        );
    }
    if !unused.is_empty() {
        let _ = write!(
            msg,
            "\n(b) rows with no code (delete the row, or mark it `retired = true`):\n  {}\n",
            unused.join("\n  ")
        );
    }
    if !malformed.is_empty() {
        let _ = write!(msg, "\n(c) malformed rows:\n  {}\n", malformed.join("\n  "));
    }
    assert!(msg.is_empty(), "switches.toml and the code disagree:{msg}");
}

#[cfg(test)]
mod collector {
    use super::*;

    fn names(src: &str, test_file: bool) -> Vec<(String, bool)> {
        scan_source(src, test_file)
    }

    #[test]
    fn skips_comment_lines() {
        let src = "// DARNER_A\n/// DARNER_B\n//! DARNER_C\n    // DARNER_D\nlet x = \"DARNER_E\";\n";
        assert_eq!(names(src, false), vec![("DARNER_E".to_string(), false)]);
    }

    #[test]
    fn finds_several_per_line_and_prefixes() {
        let got: Vec<String> = names_in_line("a(\"DARNER_X1\"); b(\"DARNER_MENU_\"); \"DARNER_\"")
            .into_iter()
            .collect();
        assert_eq!(got, ["DARNER_X1", "DARNER_MENU_"]);
    }

    #[test]
    fn cfg_test_module_is_test_code() {
        let src = "fn f() { \"DARNER_A\"; }\n#[cfg(test)]\nmod t {\n    fn g() { \"DARNER_B\"; }\n}\nfn h() { \"DARNER_C\"; }\n";
        let got = names(src, false);
        assert_eq!(
            got,
            [("DARNER_A".to_string(), false), ("DARNER_B".to_string(), true), ("DARNER_C".to_string(), false)]
        );
    }

    #[test]
    fn test_files_are_test_code() {
        assert!(is_test_file(Path::new("crates/x/tests/a.rs")));
        assert!(is_test_file(Path::new("crates/x/src/tests.rs")));
        assert!(!is_test_file(Path::new("crates/x/src/lib.rs")));
        assert!(names("\"DARNER_A\"", true)[0].1);
    }

    fn table(src: &str) -> toml::Table {
        src.parse().expect("toml")
    }

    fn code(list: &[&str]) -> BTreeMap<String, Usage> {
        list.iter().map(|n| (n.to_string(), Usage { test: false, other: true })).collect()
    }

    #[test]
    fn prefix_row_declares_longer_names() {
        let t = table("[DARNER_PAD_]\nlegacy = true\nprefix = true\n");
        let (undeclared, unused, malformed) = check(&code(&["DARNER_PAD_", "DARNER_PAD_X", "DARNER_OTHER"]), &t);
        assert_eq!(undeclared, ["DARNER_OTHER"]);
        assert!(unused.is_empty() && malformed.is_empty());
    }

    #[test]
    fn retired_rows_may_lack_code_and_new_rows_need_fields() {
        let t = table("[DARNER_OLD]\nlegacy = true\n[DARNER_GONE]\nlegacy = true\nretired = true\n[DARNER_NEW]\ntype = \"bool\"\n");
        let (_, unused, malformed) = check(&code(&["DARNER_NEW"]), &t);
        assert_eq!(unused, ["DARNER_OLD"]);
        assert_eq!(malformed.len(), 4, "{malformed:?}");
    }

    #[test]
    fn rejects_values_outside_the_allowed_sets() {
        let t = table("[DARNER_A]\nlegacy = true\ntype = \"float\"\ncategory = \"fun\"\n");
        let (_, _, malformed) = check(&code(&["DARNER_A"]), &t);
        assert_eq!(malformed.len(), 2, "{malformed:?}");
    }
}
