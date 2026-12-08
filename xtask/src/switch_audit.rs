//! `cargo xtask switch-audit`: a report on the `DARNER_*` switches. It never fails the build and
//! changes nothing; it only reads the tree.
//!
//! It compares four places where a switch name can live:
//! - the code (`*.rs` under `crates/`, `apps/`, `tools/`), with the number of read sites per
//!   reading style;
//! - the documentation (`README.md`, `docs/**/*.md`);
//! - the play profile table `SETTINGS` in `apps/darner/src/play.rs`;
//! - the F1 menu table `ITEMS` in `crates/darner-gpu/src/host/menu.rs`.
//!
//! It is a text scan, not a parse: a name built with `format!` or read through a constant is not
//! seen as a read, and the counts include tests. Treat the numbers as upper bounds for "read
//! somewhere" and as lower bounds for "read through a helper".

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Context, Result};
use walkdir::WalkDir;

const PLAY_RS: &str = "apps/darner/src/play.rs";
const MENU_RS: &str = "crates/darner-gpu/src/host/menu.rs";

/// How a name is read at a site: the callee that directly takes the quoted name.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    VarOs,
    EnvVar,
    Toggled,
    AskedFor,
    SwitchOn,
    /// Any other mention in code: a write, a table row, a test, a constant, a trailing comment.
    Other,
}

const READ_STYLES: [(Style, &str, &str); 5] = [
    (Style::VarOs, "var_os", "var_os("),
    (Style::EnvVar, "env::var", "env::var("),
    (Style::Toggled, "toggled!", "toggled!("),
    (Style::AskedFor, "asked_for!", "asked_for!("),
    (Style::SwitchOn, "switch::on", "switch::on("),
];

/// One mention of a name on one line.
#[derive(Debug, PartialEq, Eq)]
pub struct Mention {
    pub name: String,
    pub style: Style,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Every `DARNER_*` name on a line. A name that ends in `_` is a prefix (`format!("DARNER_X_{n}")`,
/// `DARNER_X_*` in prose) and is skipped, as is one glued to a longer identifier.
pub fn scan_line(line: &str) -> Vec<Mention> {
    let bytes = line.as_bytes();
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(rel) = line[from..].find("DARNER_") {
        let i = from + rel;
        let mut j = i + "DARNER_".len();
        while j < bytes.len()
            && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
        {
            j += 1;
        }
        from = j;
        let glued_before = i > 0 && is_ident(bytes[i - 1]);
        let glued_after = j < bytes.len() && bytes[j].is_ascii_lowercase();
        let name = &line[i..j];
        if glued_before || glued_after || name.len() == "DARNER_".len() || name.ends_with('_') {
            continue;
        }
        out.push(Mention {
            name: name.to_string(),
            style: classify(&line[..i]),
        });
    }
    out
}

/// The reading style from the text just before a name: `<callee>("` right in front of it.
fn classify(prefix: &str) -> Style {
    let Some(p) = prefix.strip_suffix('"') else {
        return Style::Other;
    };
    let p = p.trim_end();
    for (style, _, callee) in READ_STYLES {
        if p.ends_with(callee) {
            return style;
        }
    }
    Style::Other
}

/// Names in a doc line (styles do not matter there).
fn doc_names(line: &str) -> Vec<String> {
    scan_line(line).into_iter().map(|m| m.name).collect()
}

/// Cut the lines of a table (from the line holding `start` to the next line that starts `];`) out
/// of `text`. Returns the text without them (line numbers kept: the cut lines become empty) and the
/// cut lines.
fn cut_table(text: &str, start: &str) -> (String, Vec<String>) {
    let mut code = String::with_capacity(text.len());
    let mut table = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        if !inside && line.contains(start) {
            inside = true;
        }
        if inside {
            table.push(line.to_string());
            if line.trim_start().starts_with("];") {
                inside = false;
            }
            code.push('\n');
        } else {
            code.push_str(line);
            code.push('\n');
        }
    }
    (code, table)
}

/// Names of the `SETTINGS` rows: any name on a non-comment line of the table.
pub fn settings_names(table: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in table {
        if line.trim_start().starts_with("//") {
            continue;
        }
        out.extend(doc_names(line));
    }
    out
}

/// Names of the F1 `ITEMS` rows: `var: "DARNER_X"` or `var: CONST` with
/// `const CONST: &str = "DARNER_X";` elsewhere in the file. Returns the names and the text of the
/// file without the constant definitions.
pub fn menu_names(table: &[String], file_without_table: &str) -> (BTreeSet<String>, String) {
    let mut consts: BTreeMap<String, String> = BTreeMap::new();
    let mut stripped = String::with_capacity(file_without_table.len());
    for line in file_without_table.lines() {
        if let Some(rest) = line.strip_prefix("const ")
            && let Some((id, tail)) = rest.split_once(':')
            && tail.contains("&str")
            && let Some(m) = scan_line(tail).into_iter().next()
        {
            consts.insert(id.trim().to_string(), m.name);
            stripped.push('\n');
            continue;
        }
        stripped.push_str(line);
        stripped.push('\n');
    }
    let mut out = BTreeSet::new();
    for line in table {
        if line.trim_start().starts_with("//") {
            continue;
        }
        let mut rest = line.as_str();
        while let Some(p) = rest.find("var: ") {
            rest = &rest[p + "var: ".len()..];
            let token: String = rest
                .chars()
                .take_while(|c| *c != ',' && *c != ' ')
                .collect();
            if token.starts_with('"') {
                out.extend(doc_names(&token));
            } else if let Some(n) = consts.get(&token) {
                out.insert(n.clone());
            }
        }
    }
    (out, stripped)
}

/// What the audit knows about one name.
#[derive(Default, Debug)]
pub struct Entry {
    /// Read sites per [`READ_STYLES`] entry.
    pub reads: [usize; 5],
    /// Other mentions in code.
    pub other: usize,
    /// Mentions in scripts (`tools/`, `scripts/`: `*.ps1`, `*.py`, `*.sh`, `*.cmd`).
    pub scripts: usize,
    /// Mentions in `README.md` and `docs/`.
    pub docs: usize,
    pub in_settings: bool,
    pub in_menu: bool,
    /// `file:line` of the first read site.
    pub first_read: Option<String>,
}

impl Entry {
    pub fn read_total(&self) -> usize {
        self.reads.iter().sum()
    }
    pub fn in_code(&self) -> bool {
        self.read_total() + self.other > 0
    }
}

#[derive(Default, Debug)]
pub struct Audit {
    pub names: BTreeMap<String, Entry>,
}

impl Audit {
    fn entry(&mut self, name: &str) -> &mut Entry {
        self.names.entry(name.to_string()).or_default()
    }

    /// Add the mentions of one source file (`*.rs`). Comment-only lines are skipped.
    pub fn add_code(&mut self, file: &str, text: &str) {
        for (n, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            for m in scan_line(line) {
                let e = self.entry(&m.name);
                match READ_STYLES.iter().position(|(s, _, _)| *s == m.style) {
                    Some(k) => {
                        e.reads[k] += 1;
                        if e.first_read.is_none() {
                            e.first_read = Some(format!("{file}:{}", n + 1));
                        }
                    }
                    None => e.other += 1,
                }
            }
        }
    }

    pub fn add_script(&mut self, text: &str) {
        for line in text.lines() {
            for name in doc_names(line) {
                self.entry(&name).scripts += 1;
            }
        }
    }

    pub fn add_doc(&mut self, text: &str) {
        for line in text.lines() {
            for name in doc_names(line) {
                self.entry(&name).docs += 1;
            }
        }
    }

    /// In code, no mention in docs.
    pub fn undocumented(&self) -> Vec<&str> {
        self.pick(|e| e.in_code() && e.docs == 0)
    }
    /// Named in docs, no mention in code, scripts or the SETTINGS/F1 tables (those are `table_only`).
    pub fn stale_docs(&self) -> Vec<&str> {
        self.pick(|e| e.docs > 0 && !e.in_code() && e.scripts == 0 && !e.in_settings && !e.in_menu)
    }
    /// In SETTINGS or the F1 table, no mention in code outside those tables.
    pub fn table_only(&self) -> Vec<&str> {
        self.pick(|e| (e.in_settings || e.in_menu) && !e.in_code())
    }
    /// Exactly one read site (any style).
    pub fn single_read(&self) -> Vec<&str> {
        self.pick(|e| e.read_total() == 1)
    }
    /// In code but never at a read site the scan understands.
    pub fn never_read(&self) -> Vec<&str> {
        self.pick(|e| e.in_code() && e.read_total() == 0)
    }

    fn pick(&self, f: impl Fn(&Entry) -> bool) -> Vec<&str> {
        self.names
            .iter()
            .filter(|(_, e)| f(e))
            .map(|(n, _)| n.as_str())
            .collect()
    }

    pub fn style_totals(&self) -> [usize; 5] {
        let mut t = [0; 5];
        for e in self.names.values() {
            for (k, c) in e.reads.iter().enumerate() {
                t[k] += c;
            }
        }
        t
    }
}

fn skip_dir(name: &str) -> bool {
    matches!(name, "target" | ".git" | ".claude" | "node_modules")
}

fn files_under(root: &Path, dir: &str, exts: &[&str]) -> Vec<std::path::PathBuf> {
    let base = root.join(dir);
    if !base.is_dir() {
        return Vec::new();
    }
    let mut out: Vec<_> = WalkDir::new(&base)
        .into_iter()
        .filter_entry(|e| !(e.file_type().is_dir() && skip_dir(&e.file_name().to_string_lossy())))
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| exts.contains(&x))
        })
        .map(|e| e.into_path())
        .collect();
    out.sort();
    out
}

fn rel(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// Scan the working tree under `root`.
pub fn collect(root: &Path) -> Result<Audit> {
    let mut audit = Audit::default();
    let mut settings = BTreeSet::new();
    let mut menu = BTreeSet::new();

    for dir in ["crates", "apps", "tools"] {
        for path in files_under(root, dir, &["rs"]) {
            let name = rel(root, &path);
            let text = std::fs::read_to_string(&path).with_context(|| format!("reading {name}"))?;
            if name == PLAY_RS {
                let (code, table) = cut_table(&text, "const SETTINGS");
                settings = settings_names(&table);
                audit.add_code(&name, &code);
            } else if name == MENU_RS {
                let (code, table) = cut_table(&text, "const ITEMS");
                let (names, code) = menu_names(&table, &code);
                menu = names;
                audit.add_code(&name, &code);
            } else {
                audit.add_code(&name, &text);
            }
        }
    }
    for dir in ["tools", "scripts"] {
        for path in files_under(root, dir, &["ps1", "py", "sh", "cmd"]) {
            if let Ok(text) = std::fs::read_to_string(&path) {
                audit.add_script(&text);
            }
        }
    }
    let mut docs = files_under(root, "docs", &["md"]);
    docs.push(root.join("README.md"));
    for path in docs {
        if let Ok(text) = std::fs::read_to_string(&path) {
            audit.add_doc(&text);
        }
    }
    for n in settings {
        audit.entry(&n).in_settings = true;
    }
    for n in menu {
        audit.entry(&n).in_menu = true;
    }
    Ok(audit)
}

fn list(out: &mut String, title: &str, names: &[&str], audit: &Audit, with_site: bool) {
    let _ = writeln!(out, "\n## {title} ({})\n", names.len());
    for n in names {
        if with_site {
            let site = audit.names[*n].first_read.as_deref().unwrap_or("-");
            let _ = writeln!(out, "- `{n}` ({site})");
        } else {
            let _ = writeln!(out, "- `{n}`");
        }
    }
}

/// The markdown report. `table` adds one row per name.
pub fn render_markdown(audit: &Audit, table: bool) -> String {
    let mut out = String::new();
    let t = audit.style_totals();
    let in_code = audit.names.values().filter(|e| e.in_code()).count();
    let in_docs = audit.names.values().filter(|e| e.docs > 0).count();
    let in_settings = audit.names.values().filter(|e| e.in_settings).count();
    let in_menu = audit.names.values().filter(|e| e.in_menu).count();
    out.push_str("# Switch audit (report only)\n\n");
    out.push_str("Text scan of `crates/`, `apps/`, `tools/`, `docs/` and `README.md`. Counts include tests; a name read through `format!` or a constant is not seen as a read.\n\n");
    out.push_str("| What | Count |\n|---|---|\n");
    let _ = writeln!(
        out,
        "| distinct names found anywhere | {} |",
        audit.names.len()
    );
    let _ = writeln!(out, "| in code | {in_code} |");
    let _ = writeln!(out, "| in README/docs | {in_docs} |");
    let _ = writeln!(out, "| in SETTINGS (play.rs) | {in_settings} |");
    let _ = writeln!(out, "| in F1 ITEMS (menu.rs) | {in_menu} |");
    let _ = writeln!(
        out,
        "| in code, not documented | {} |",
        audit.undocumented().len()
    );
    let _ = writeln!(
        out,
        "| documented, not in code or scripts (stale docs) | {} |",
        audit.stale_docs().len()
    );
    let _ = writeln!(
        out,
        "| in SETTINGS/F1, not in code | {} |",
        audit.table_only().len()
    );
    let _ = writeln!(
        out,
        "| read at exactly one site | {} |",
        audit.single_read().len()
    );
    let _ = writeln!(
        out,
        "| in code, no recognised read site | {} |",
        audit.never_read().len()
    );
    out.push_str("\nRead sites by style: ");
    let parts: Vec<String> = READ_STYLES
        .iter()
        .zip(t)
        .map(|((_, label, _), c)| format!("{label} {c}"))
        .collect();
    out.push_str(&parts.join(", "));
    out.push('\n');
    list(
        &mut out,
        "In code, not documented",
        &audit.undocumented(),
        audit,
        false,
    );
    list(
        &mut out,
        "Documented, not in code (stale docs)",
        &audit.stale_docs(),
        audit,
        false,
    );
    list(
        &mut out,
        "In SETTINGS/F1, not in code",
        &audit.table_only(),
        audit,
        false,
    );
    list(
        &mut out,
        "Read at exactly one site",
        &audit.single_read(),
        audit,
        true,
    );
    if table {
        out.push_str("\n## All names\n\n");
        out.push_str("| name | reads | var_os | env::var | toggled! | asked_for! | switch::on | other | scripts | docs | SETTINGS | F1 |\n");
        out.push_str("|---|---|---|---|---|---|---|---|---|---|---|---|\n");
        for (n, e) in &audit.names {
            let _ = writeln!(
                out,
                "| `{n}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
                e.read_total(),
                e.reads[0],
                e.reads[1],
                e.reads[2],
                e.reads[3],
                e.reads[4],
                e.other,
                e.scripts,
                e.docs,
                if e.in_settings { "yes" } else { "" },
                if e.in_menu { "yes" } else { "" },
            );
        }
    }
    out
}

/// The JSON report: summary counts and one object per name. Names are `[A-Z0-9_]`, so no escaping.
pub fn render_json(audit: &Audit) -> String {
    let mut out = String::from("{\n  \"summary\": {");
    let _ = write!(
        out,
        "\"names\": {}, \"undocumented\": {}, \"stale_docs\": {}, \"table_only\": {}, \"single_read\": {}, \"never_read\": {}",
        audit.names.len(),
        audit.undocumented().len(),
        audit.stale_docs().len(),
        audit.table_only().len(),
        audit.single_read().len(),
        audit.never_read().len(),
    );
    out.push_str("},\n  \"names\": {\n");
    let last = audit.names.len().saturating_sub(1);
    for (i, (n, e)) in audit.names.iter().enumerate() {
        let _ = write!(
            out,
            "    \"{n}\": {{\"var_os\": {}, \"env_var\": {}, \"toggled\": {}, \"asked_for\": {}, \"switch_on\": {}, \"other\": {}, \"scripts\": {}, \"docs\": {}, \"settings\": {}, \"menu\": {}, \"first_read\": ",
            e.reads[0],
            e.reads[1],
            e.reads[2],
            e.reads[3],
            e.reads[4],
            e.other,
            e.scripts,
            e.docs,
            e.in_settings,
            e.in_menu
        );
        match &e.first_read {
            Some(s) => {
                let _ = write!(out, "\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""));
            }
            None => out.push_str("null"),
        }
        out.push('}');
        out.push_str(if i == last { "\n" } else { ",\n" });
    }
    out.push_str("  }\n}\n");
    out
}

pub fn run(root: &Path, json: bool, table: bool) -> Result<()> {
    let audit = collect(root)?;
    if json {
        print!("{}", render_json(&audit));
    } else {
        print!("{}", render_markdown(&audit, table));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn styles(line: &str) -> Vec<(String, Style)> {
        scan_line(line)
            .into_iter()
            .map(|m| (m.name, m.style))
            .collect()
    }

    #[test]
    fn classifies_read_styles() {
        assert_eq!(
            styles(r#"std::env::var_os("DARNER_A")"#),
            [("DARNER_A".into(), Style::VarOs)]
        );
        assert_eq!(
            styles(r#"if std::env::var( "DARNER_B").is_ok()"#),
            [("DARNER_B".into(), Style::EnvVar)]
        );
        assert_eq!(
            styles(r#"toggled!("DARNER_C")"#),
            [("DARNER_C".into(), Style::Toggled)]
        );
        assert_eq!(
            styles(r#"asked_for!("DARNER_D")"#),
            [("DARNER_D".into(), Style::AskedFor)]
        );
        assert_eq!(
            styles(r#"switch::on("DARNER_E")"#),
            [("DARNER_E".into(), Style::SwitchOn)]
        );
        assert_eq!(
            styles(r#"set_var("DARNER_F", "1")"#),
            [("DARNER_F".into(), Style::Other)]
        );
        assert_eq!(
            styles(r#"let v = ("DARNER_G", "1");"#),
            [("DARNER_G".into(), Style::Other)]
        );
    }

    #[test]
    fn skips_prefixes_and_glued_names() {
        assert!(scan_line(r#"format!("DARNER_PIECE_{n}")"#).is_empty());
        assert!(scan_line("`DARNER_*`").is_empty());
        assert!(scan_line("XDARNER_A and DARNER_ and DARNER_x").is_empty());
        assert_eq!(styles("`DARNER_A=1` and `DARNER_B_2`").len(), 2);
    }

    #[test]
    fn several_names_on_a_line() {
        let m = styles(r#"var_os("DARNER_A").or(var_os("DARNER_B"))"#);
        assert_eq!(
            m,
            [
                ("DARNER_A".into(), Style::VarOs),
                ("DARNER_B".into(), Style::VarOs)
            ]
        );
    }

    #[test]
    fn code_skips_comment_lines() {
        let mut a = Audit::default();
        a.add_code(
            "x.rs",
            "// DARNER_A\nlet _ = var_os(\"DARNER_B\"); // DARNER_C\n",
        );
        assert!(!a.names.contains_key("DARNER_A"));
        assert_eq!(a.names["DARNER_B"].reads[0], 1);
        assert_eq!(a.names["DARNER_B"].first_read.as_deref(), Some("x.rs:2"));
        assert_eq!(a.names["DARNER_C"].other, 1);
    }

    #[test]
    fn cuts_the_settings_table() {
        let src = "fn a() { var_os(\"DARNER_X\"); }\nconst SETTINGS: &[(&str, &str)] = &[\n    // DARNER_NOTE\n    (\"DARNER_X\", \"1\"),\n    (\"DARNER_Y\", \"2\"),\n];\nfn b() {}\n";
        let (code, table) = cut_table(src, "const SETTINGS");
        assert_eq!(code.lines().count(), src.lines().count());
        assert!(!code.contains("DARNER_Y"));
        assert!(code.contains("fn b()"));
        let names = settings_names(&table);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["DARNER_X", "DARNER_Y"]
        );
    }

    #[test]
    fn menu_resolves_constants() {
        let src = "const PRESET: &str = \"DARNER_PRESET\";\nconst ITEMS: &[Item] = &[\n    Item { var: PRESET, label: \"a\", live: false },\n    Item { var: \"DARNER_LIT\", label: \"b\", live: true },\n    Item { var: MISSING, label: \"c\", live: true },\n];\n";
        let (code, table) = cut_table(src, "const ITEMS");
        let (names, stripped) = menu_names(&table, &code);
        assert_eq!(
            names.into_iter().collect::<Vec<_>>(),
            ["DARNER_LIT", "DARNER_PRESET"]
        );
        assert!(!stripped.contains("DARNER_PRESET"));
    }

    fn fixture() -> Audit {
        let mut a = Audit::default();
        a.add_code("a.rs", "var_os(\"DARNER_BOTH\"); toggled!(\"DARNER_BOTH\"); var_os(\"DARNER_CODE_ONLY\");\nlet _ = \"DARNER_NO_READ\";");
        a.add_doc(
            "| `DARNER_BOTH=1` | text |\n| `DARNER_DOC_ONLY=1` | text |\n| `DARNER_TABLE` | text |",
        );
        a.add_script("$env:DARNER_SCRIPTED = '1'");
        a.add_doc("DARNER_SCRIPTED");
        a.entry("DARNER_TABLE").in_settings = true;
        a
    }

    #[test]
    fn summary_lists() {
        let a = fixture();
        assert_eq!(a.undocumented(), ["DARNER_CODE_ONLY", "DARNER_NO_READ"]);
        assert_eq!(a.stale_docs(), ["DARNER_DOC_ONLY"]);
        assert_eq!(a.table_only(), ["DARNER_TABLE"]);
        assert_eq!(a.single_read(), ["DARNER_CODE_ONLY"]);
        assert_eq!(a.never_read(), ["DARNER_NO_READ"]);
        assert_eq!(a.style_totals(), [2, 0, 1, 0, 0]);
    }

    #[test]
    fn reports_render() {
        let a = fixture();
        let md = render_markdown(&a, true);
        assert!(md.contains("| in code, not documented | 2 |"));
        assert!(md.contains("| `DARNER_BOTH` | 2 | 1 | 0 | 1 |"));
        let js = render_json(&a);
        assert!(js.contains("\"DARNER_BOTH\": {\"var_os\": 1"));
        assert!(js.contains("\"first_read\": null"));
        assert!(js.trim_end().ends_with('}'));
    }
}
