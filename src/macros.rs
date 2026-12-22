//! Seeing inside Rust macro calls.
//!
//! The grammar hands over a macro's arguments as bare tokens, so the branches
//! and closures in `tokio::select!` or `assert!` have no nodes to count. Most
//! arguments are ordinary expressions, though: rewriting the separators turns
//! them into a block of statements that parses as usual. Every rewrite keeps
//! its length, so the resulting nodes sit where the originals do.

use tree_sitter::{Node, Parser, Tree};

/// Whether a macro's arguments are code to generate or print rather than code
/// that runs here: `quote!`, the likes of `parse_quote!` and `quote_spanned!`,
/// and the wrappers around them that derive macros define.
fn is_inert(name: &str) -> bool {
    name == "stringify" || name.split('_').any(|word| word == "quote")
}

/// What a macro call turned out to contain.
pub struct Expansion {
    /// Decision points that `tree` does not show.
    pub decisions: u32,
    /// The arguments as statements, unless they are not Rust.
    pub tree: Option<Tree>,
}

pub struct Expander {
    parser: Parser,
    /// The source, with the arguments parsed so far rewritten.
    buffer: Vec<u8>,
}

impl Expander {
    pub fn new(src: &[u8]) -> Self {
        let mut parser = Parser::new();
        parser
            .set_language(&tree_sitter_rust::LANGUAGE.into())
            .expect("the Rust grammar loads");
        Self {
            parser,
            buffer: src.to_vec(),
        }
    }

    /// Look inside a `macro_invocation`. `None` when nothing there could count.
    pub fn expand(&mut self, call: Node, src: &[u8]) -> Option<Expansion> {
        let path = call.child_by_field_name("macro")?.utf8_text(src).ok()?;
        let name = path.rsplit("::").next().unwrap_or(path).trim();
        let arguments = children(call)
            .into_iter()
            .find(|child| child.kind() == "token_tree")?;
        if is_inert(name) || !may_branch(arguments) {
            return None;
        }

        let select = name.starts_with("select");
        let arms = self.rewrite(arguments, src, select);
        match self.parse(arguments) {
            Some(tree) if !tree.root_node().has_error() => Some(Expansion {
                decisions: arms,
                tree: Some(tree),
            }),
            _ => Some(Expansion {
                decisions: count_tokens(arguments, src, select),
                tree: None,
            }),
        }
    }

    fn parse(&mut self, arguments: Node) -> Option<Tree> {
        self.parser.set_included_ranges(&[arguments.range()]).ok()?;
        self.parser.parse(&self.buffer, None)
    }

    /// `(a && b, "why")` -> `{a && b; "why"}`. In a `select!` the arms
    /// `pattern = future, if ready => handler` become statements as well, and
    /// are counted because nothing in the result says they were arms.
    fn rewrite(&mut self, arguments: Node, src: &[u8], select: bool) -> u32 {
        let tokens = children(arguments);
        let mut arms = 0;
        let mut in_parameters = false;
        for (i, token) in tokens.iter().enumerate() {
            let previous = i.checked_sub(1).map(|i| tokens[i]);
            let is_last = i + 1 == tokens.len();
            match token.kind() {
                _ if i == 0 => self.put(*token, b"{"),
                _ if is_last => self.put(*token, b"}"),
                // `|a, b| …`: the comma is not between arguments.
                "|" => in_parameters = !in_parameters && !is_operand(previous, src),
                "," if !in_parameters => self.put(*token, b";"),
                "=>" if select => {
                    arms += 1;
                    self.put(*token, b";");
                }
                "->" if select => self.put(*token, b";"),
                // An arm's precondition is a guard, and guards do not count.
                "if" if select && previous.is_some_and(|p| p.kind() == ",") => {
                    self.put(*token, b"");
                }
                _ if select && is_else(*token, src) && tokens[i + 1].kind() == "=>" => {
                    self.put(*token, b"0");
                }
                _ => {}
            }
        }
        arms
    }

    /// Overwrite `token`, padding with spaces to its original length.
    fn put(&mut self, token: Node, text: &[u8]) {
        let slot = &mut self.buffer[token.byte_range()];
        slot.fill(b' ');
        slot[..text.len()].copy_from_slice(text);
    }
}

/// Whether anything in here could be a decision or define a function.
fn may_branch(tree: Node) -> bool {
    children(tree).into_iter().any(|token| match token.kind() {
        "token_tree" => may_branch(token),
        "if" | "while" | "for" | "loop" | "match" | "&&" | "||" | "|" | "?" | "=>" | "let"
        | "fn" => true,
        _ => false,
    })
}

/// Decision points in arguments that are not Rust, judged token by token.
/// `arms` says that each `=>` directly in `tree` begins one.
fn count_tokens(tree: Node, src: &[u8], arms: bool) -> u32 {
    let tokens = children(tree);
    let mut count = 0;
    let mut in_match = false;
    for (i, token) in tokens.iter().enumerate() {
        let previous = i.checked_sub(1).map(|i| tokens[i]);
        let after_operand = is_operand(previous, src);
        // `Token![while]` names a keyword; only the closing bracket follows it.
        let alone = i + 2 >= tokens.len();
        count += match token.kind() {
            "if" | "while" | "for" | "loop" if alone => 0,
            "token_tree" => {
                let body = in_match && token.child(0).is_some_and(|open| open.kind() == "{");
                in_match &= !body;
                count_tokens(*token, src, body)
            }
            "match" => {
                in_match = true;
                0
            }
            "while" | "loop" => 1,
            "=>" => u32::from(arms),
            // Among arms, `pattern if …` and `future, if …` are guards.
            "if" => u32::from(!arms || !after_operand && previous.is_none_or(|p| p.kind() != ",")),
            // Not `impl A for B` or `for<'a>`.
            "for" => {
                let binder = tokens.get(i + 1).is_some_and(|next| next.kind() == "<");
                let names = previous.is_some_and(|p| matches!(p.kind(), "identifier" | ">"));
                u32::from(!binder && !names)
            }
            // Not `&&reference`, `|| closure` or the `?debug` of `tracing`.
            "&&" | "||" | "?" => u32::from(after_operand),
            _ => 0,
        };
    }
    count
}

/// Whether `token` can end an expression, making what follows it an operator.
fn is_operand(token: Option<Node>, src: &[u8]) -> bool {
    token.is_some_and(|token| {
        let kind = token.kind();
        kind.ends_with("_literal")
            || matches!(kind, "token_tree" | "self" | "metavariable" | "?")
            || kind == "identifier" && !is_else(token, src)
    })
}

/// The grammar reads a bare `else` as an identifier.
fn is_else(token: Node, src: &[u8]) -> bool {
    token.utf8_text(src) == Ok("else")
}

fn children(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}
