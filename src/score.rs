//! Function discovery and CRAP scoring.
//!
//! Cyclomatic complexity is `1 + decisions`, where a decision is a literal
//! branch site in the function's own body. Nested functions are excluded from
//! their parent's count and scored on their own row, so a file's rows are
//! additive and coverage attribution stays coherent.

use crate::lang::{Lang, Spec, is_operator};
use crate::macros::Expander;
use tree_sitter::{Node, Tree};

#[derive(Debug, Clone)]
pub struct Func {
    pub name: String,
    pub scope: Option<String>,
    /// One-line excerpt of the declaration, only when requested.
    pub sig: Option<String>,
    pub line: u32,
    pub end_line: u32,
    pub cc: u32,
    /// Where the function sits, for attributing coverage to it.
    pub span: Span,
    /// Functions defined directly inside this one; their lines are theirs.
    pub nested: Vec<Span>,
}

/// The extent of a function in the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    /// 1-based line, 0-based byte column.
    pub start: (u32, u32),
    pub end: (u32, u32),
    /// First and last line that belong to this function alone. The line in
    /// `const f = () => {` runs when `f` is *defined*, and so does its `};`, so
    /// counting them would credit a function nobody called. Empty (`first > last`) when the
    /// function shares every line it is on.
    pub own: (u32, u32),
}

impl Span {
    fn of(node: Node, src: &[u8]) -> Self {
        let (from, to) = (node.start_position(), node.end_position());
        let start = (from.row as u32 + 1, from.column as u32);
        let end = (to.row as u32 + 1, to.column as u32);
        let before = &src[node.start_byte() - from.column..node.start_byte()];
        let after = src[node.end_byte()..].split(|b| *b == b'\n').next();
        let shares_first = !before.iter().all(u8::is_ascii_whitespace);
        let shares_last = !after
            .unwrap_or_default()
            .iter()
            .all(u8::is_ascii_whitespace);
        Self {
            start,
            end,
            own: (
                start.0 + u32::from(shares_first),
                end.0 - u32::from(shares_last),
            ),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    pub include_tests: bool,
    pub snippet: bool,
}

/// CRAP(m) = cc² × (1 − cov/100)³ + cc
///
/// `cov` of `None` means "not measured", which is scored as zero coverage —
/// the worst case, which is what you want from a risk metric.
pub fn crap(cc: u32, cov: Option<f64>) -> f64 {
    let cc = f64::from(cc);
    let covered = cov.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0;
    cc * cc * (1.0 - covered).powi(3) + cc
}

/// Severity bands scale with the threshold: `warn` above it, `crit` above
/// twice it. The defaults (30/60) reproduce the classic crap4j bands.
pub fn severity(crap: f64, threshold: f64) -> &'static str {
    if crap > threshold * 2.0 {
        "crit"
    } else if crap > threshold {
        "warn"
    } else {
        "ok"
    }
}

/// Minimum work to clear the threshold, from crap4j: one test per uncovered
/// point, plus one extract-method per threshold's worth of complexity.
pub fn crap_load(cc: u32, cov: Option<f64>, threshold: f64) -> f64 {
    let cc = f64::from(cc);
    cc * (1.0 - cov.unwrap_or(0.0).clamp(0.0, 100.0) / 100.0) + cc / threshold
}

pub fn discover(tree: &Tree, src: &[u8], lang: Lang, options: Options) -> Vec<Func> {
    let mut walker = Walker {
        src,
        lang,
        options,
        expander: (lang == Lang::Rust).then(|| Expander::new(src)),
        out: Vec::new(),
    };
    walker.walk(tree.root_node(), None, None);
    walker.out
}

struct Walker<'a> {
    src: &'a [u8],
    lang: Lang,
    options: Options,
    /// Only Rust hides code inside macro calls.
    expander: Option<Expander>,
    out: Vec<Func>,
}

impl Walker<'_> {
    /// Visit `root` and everything under it. Each node carries the scope that
    /// qualifies its name and the index in `out` of the function enclosing it,
    /// which is the one its decisions belong to.
    fn walk(&mut self, root: Node, scope: Option<String>, enclosing: Option<usize>) {
        let mut stack = vec![(root, scope, enclosing)];
        while let Some((node, mut scope, mut enclosing)) = stack.pop() {
            if !self.options.include_tests
                && self.lang == Lang::Rust
                && is_rust_test(node, self.src)
            {
                continue;
            }

            if self.lang.is_function(node.kind()) {
                (scope, enclosing) = self.enter(node, scope, enclosing);
            } else {
                self.decide(enclosing, decisions(node, self.src, self.lang.spec()));
                scope = scope_name(node, self.src, self.lang).or(scope);
            }

            if node.kind() == "macro_invocation"
                && let Some(expander) = &mut self.expander
                && let Some(found) = expander.expand(node, self.src)
            {
                self.decide(enclosing, found.decisions);
                if let Some(tree) = found.tree {
                    self.walk(tree.root_node(), scope.clone(), enclosing);
                }
            }

            for child in children_of(node).into_iter().rev() {
                stack.push((child, scope.clone(), enclosing));
            }
        }
    }

    fn decide(&mut self, enclosing: Option<usize>, count: u32) {
        if let Some(func) = enclosing {
            self.out[func].cc += count;
        }
    }

    /// Record a function; returns the scope and enclosing index for its body.
    fn enter(
        &mut self,
        node: Node,
        scope: Option<String>,
        enclosing: Option<usize>,
    ) -> (Option<String>, Option<usize>) {
        let name = func_name(node, self.src);
        let scope = if self.lang == Lang::Go && node.kind() == "method_declaration" {
            go_receiver(node, self.src).or(scope)
        } else {
            scope
        };
        let display = match &scope {
            Some(s) => format!("{s}.{name}"),
            None => name.clone(),
        };
        let span = Span::of(node, self.src);
        if let Some(parent) = enclosing {
            self.out[parent].nested.push(span);
        }
        self.out.push(Func {
            name,
            scope,
            sig: self.options.snippet.then(|| signature(node, self.src)),
            line: span.start.0,
            end_line: span.end.0,
            cc: 1,
            span,
            nested: Vec::new(),
        });
        (Some(display), Some(self.out.len() - 1))
    }
}

/// Decision points contributed by this node alone.
fn decisions(node: Node, src: &[u8], spec: &Spec) -> u32 {
    let kind = node.kind();
    if spec.branches.contains(&kind) {
        return 1;
    }
    if is_operator(kind) {
        let op = node.child_by_field_name("operator");
        return u32::from(op.is_some_and(|op| spec.ops.contains(&node_text(op, src))));
    }
    match kind {
        // Rust's `if let Some(x) = a && b`: the `&&`s are bare tokens here,
        // not the binary expressions they are everywhere else.
        "let_chain" => children_of(node)
            .iter()
            .filter(|child| child.kind() == "&&")
            .count() as u32,
        // Rust's `let … else { … }`.
        "let_declaration" => u32::from(node.child_by_field_name("alternative").is_some()),
        _ => 0,
    }
}

/// The declaration's first line, which is almost always the signature.
fn signature(node: Node, src: &[u8]) -> String {
    let start = node.start_byte();
    let end = src[start..]
        .iter()
        .position(|b| *b == b'\n')
        .map_or(node.end_byte(), |offset| start + offset);
    norm(&String::from_utf8_lossy(&src[start..end]), 100)
}

fn children_of(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

fn node_text<'a>(node: Node, src: &'a [u8]) -> &'a str {
    node.utf8_text(src).unwrap_or("")
}

/// Collapse whitespace and cap the length, so names cannot bloat the output.
fn norm(s: &str, max: usize) -> String {
    let mut out = String::with_capacity(s.len().min(max));
    let mut prev_space = false;
    let mut truncated = false;
    for ch in s.chars() {
        if out.len() >= max {
            truncated = true;
            break;
        }
        if ch.is_whitespace() {
            if !out.is_empty() && !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    let mut out = out.trim_end().to_string();
    if truncated {
        out.push('…');
    }
    out
}

/// Scopes that are not functions but still qualify names: `impl Foo`,
/// `class Service`, `mod tests`.
fn scope_name(node: Node, src: &[u8], lang: Lang) -> Option<String> {
    let kind = node.kind();
    let text = |field: &str| {
        node.child_by_field_name(field)
            .map(|n| norm(node_text(n, src), 48))
            .filter(|s| !s.is_empty())
    };
    match lang {
        Lang::Rust => match kind {
            "impl_item" => text("type").map(|t| format!("impl {t}")),
            "trait_item" | "mod_item" => text("name"),
            _ => None,
        },
        Lang::Ts | Lang::Tsx => match kind {
            "class_declaration" | "abstract_class_declaration" | "class" => text("name"),
            _ => None,
        },
        Lang::Go | Lang::Lua => None,
    }
}

fn func_name(node: Node, src: &[u8]) -> String {
    if let Some(n) = node.child_by_field_name("name") {
        let t = norm(node_text(n, src), 64);
        if !t.is_empty() {
            return t;
        }
    }
    if let Some(parent) = node.parent()
        && let Some(name) = assigned_name(parent, src)
    {
        return name;
    }
    "<anonymous>".to_string()
}

/// `const handler = () => {}`, `x = function() end`, `let f = || {}` — recover
/// the binding the function was assigned to, but only when it is the direct
/// value (a closure passed as an argument stays anonymous).
fn assigned_name(node: Node, src: &[u8]) -> Option<String> {
    let field = match node.kind() {
        "variable_declarator"
        | "public_field_definition"
        | "field_definition"
        | "field"
        | "property_signature" => "name",
        "pair" => "key",
        "let_declaration" | "static_item" => "pattern",
        "assignment_expression" | "assignment_statement" | "short_var_declaration" => {
            // Lua spells the target `(assignment_statement (variable_list …))`
            // rather than a field; Go uses a `left` field.
            let mut cursor = node.walk();
            let target = node
                .children(&mut cursor)
                .find(|c| c.kind() == "variable_list")
                .or_else(|| node.child_by_field_name("left"))?;
            return Some(norm(node_text(target, src), 64)).filter(|s| !s.is_empty());
        }
        "expression_list" => {
            // Go wraps the bound value (`f := func(){}`) in an expression_list;
            // Lua does the same for `local f = function() end`.
            let grandparent = node.parent()?;
            return match grandparent.kind() {
                "short_var_declaration" | "assignment_statement" => assigned_name(grandparent, src),
                _ => None,
            };
        }
        _ => return None,
    };
    let named = node.child_by_field_name(field)?;
    let t = norm(node_text(named, src), 64);
    (!t.is_empty()).then_some(t)
}

fn go_receiver(node: Node, src: &[u8]) -> Option<String> {
    let recv = node.child_by_field_name("receiver")?;
    let decl = recv.named_child(0)?;
    let ty = decl.child_by_field_name("type")?;
    let t = norm(node_text(ty, src), 48);
    Some(t.trim_start_matches('*').to_string()).filter(|s| !s.is_empty())
}

/// Rust test code: anything `#[test]`-like or compiled only for tests, whether
/// an attribute on the item says so or `#![cfg(test)]` at the top of the file.
fn is_rust_test(node: Node, src: &[u8]) -> bool {
    if node.kind() == "source_file" {
        return children_of(node)
            .iter()
            .any(|n| n.kind() == "inner_attribute_item" && marks_test(node_text(*n, src)));
    }
    if !matches!(
        node.kind(),
        "function_item" | "mod_item" | "impl_item" | "trait_item" | "closure_expression"
    ) {
        return false;
    }
    // Attributes are siblings that precede the item.
    let mut sibling = node.prev_sibling();
    while let Some(s) = sibling {
        match s.kind() {
            "attribute_item" if marks_test(node_text(s, src)) => return true,
            "attribute_item" | "line_comment" | "block_comment" => {}
            _ => break,
        }
        sibling = s.prev_sibling();
    }
    false
}

/// Whether an attribute makes its item test-only. Only the attribute's own path
/// and a `cfg` predicate count: `#[cfg(feature = "latest")]` and
/// `#[doc = "a test"]` mention tests without being one.
fn marks_test(attribute: &str) -> bool {
    let body: String = attribute
        .trim_start_matches(['#', '!', '['])
        .trim_end_matches(']')
        .split_whitespace()
        .collect();
    let end = body.find(['(', '=']).unwrap_or(body.len());
    let (path, arguments) = body.split_at(end);
    if path == "cfg" {
        let predicate = arguments
            .strip_prefix('(')
            .and_then(|a| a.strip_suffix(')'))
            .unwrap_or_default();
        return cfg_without_test(predicate) == Some(false);
    }
    // `test`, `tokio::test`, `test_case`, `rstest`, `wasm_bindgen_test`
    let name = path.rsplit("::").next().unwrap_or(path);
    name == "rstest" || name.split('_').any(|word| word == "test")
}

/// What a `cfg` predicate evaluates to in a build without `test`; `None` when
/// that depends on something else. `Some(false)` therefore means test-only,
/// which `any(test, feature = "x")` and `not(test)` are not.
fn cfg_without_test(predicate: &str) -> Option<bool> {
    if predicate == "test" {
        return Some(false);
    }
    let (operator, rest) = predicate.split_once('(')?;
    let arguments = split_arguments(rest.strip_suffix(')')?);
    let mut values = arguments.iter().map(|a| cfg_without_test(a));
    match operator {
        "not" => values.next()?.map(|value| !value),
        // Decided by the first argument known to be false (or true, for `any`),
        // and otherwise only if every argument is known.
        "all" | "any" => {
            let decisive = operator == "any";
            let values: Vec<_> = values.collect();
            if values.contains(&Some(decisive)) {
                Some(decisive)
            } else if values.contains(&None) {
                None
            } else {
                Some(!decisive)
            }
        }
        _ => None,
    }
}

/// Split on the commas that are outside any parentheses or string.
fn split_arguments(text: &str) -> Vec<&str> {
    let mut depth = 0i32;
    let mut quoted = false;
    text.split(|c| {
        match c {
            '"' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            _ => {}
        }
        c == ',' && depth == 0 && !quoted
    })
    .filter(|argument| !argument.is_empty())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crap_matches_the_published_worked_examples() {
        // cc 12, 0% coverage -> 156
        assert!((crap(12, Some(0.0)) - 156.0).abs() < 1e-9);
        // 100% coverage -> complexity alone
        assert!((crap(4, Some(100.0)) - 4.0).abs() < 1e-9);
        // cc 10, 50% -> 10² × 0.5³ + 10 = 22.5
        assert!((crap(10, Some(50.0)) - 22.5).abs() < 1e-9);
        // unmeasured coverage is scored as uncovered
        assert!((crap(6, None) - 42.0).abs() < 1e-9);
    }

    #[test]
    fn crap_load_uses_the_configured_threshold() {
        // cc 60, uncovered: 60 tests + 60/30 extract-methods
        assert!((crap_load(60, Some(0.0), 30.0) - 62.0).abs() < 1e-9);
        // the same method against a stricter threshold needs more splitting
        assert!((crap_load(60, Some(0.0), 10.0) - 66.0).abs() < 1e-9);
        // half covered: 30 tests left, plus the splits
        assert!((crap_load(60, Some(50.0), 30.0) - 32.0).abs() < 1e-9);
    }

    #[test]
    fn severity_bands() {
        assert_eq!(severity(30.0, 30.0), "ok");
        assert_eq!(severity(30.1, 30.0), "warn");
        assert_eq!(severity(60.0, 30.0), "warn");
        assert_eq!(severity(60.1, 30.0), "crit");
    }

    #[test]
    fn only_test_attributes_mark_tests() {
        for attribute in [
            "#[test]",
            "#[tokio::test(flavor = \"multi_thread\")]",
            "#[rstest]",
            "#[test_case(1, 2)]",
            "#[wasm_bindgen_test]",
            "#[cfg(test)]",
            "#![cfg(test)]",
            "#[cfg(all(test, not(windows)))]",
            "#[cfg(all(feature = \"a,b)\", test))]",
            "#[cfg(any(test, all(unix, test)))]",
            "#[cfg(not(not(test)))]",
        ] {
            assert!(marks_test(attribute), "{attribute}");
        }
        for attribute in [
            "#[cfg(not(test))]",
            "#[cfg(feature = \"latest\")]",
            "#[cfg(any(test, feature = \"testing\"))]",
            "#[cfg(all(unix, not(test)))]",
            "#[cfg_attr(test, derive(Debug))]",
            "#[doc = \"a test\"]",
            "#[deprecated(note = \"use the latest\")]",
            "#[inline]",
        ] {
            assert!(!marks_test(attribute), "{attribute}");
        }
    }

    #[test]
    fn name_normalisation() {
        assert_eq!(norm("  a\n b\t c  ", 32), "a b c");
        assert_eq!(norm("abcdef", 3), "abc…");
    }
}
