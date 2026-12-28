//! Pure, non-executing, source-bound inspection of shell syntax accepted by Brush.
//!
//! Copied unchanged from agent-bridle-tool-shell (`agent-bridle-tool-shell/src/shell_inspect.rs`)
//! so newt-core can inspect shell syntax without a bridle crate (#3160, the `confine`
//! feature). `shell_inspect_parity_tests` holds it equal to bridle's while bridle is a
//! dependency. `known_delegated_programs` adds a best-effort diagnostic query
//! without changing that strict projection.

// The inherited inspector keeps bridle's formatting.
#![allow(clippy::semicolon_if_nothing_returned)]

use brush_parser::ast::{
    AndOr, ArithmeticExpr, AssignmentName, AssignmentValue, Command, CommandPrefixOrSuffixItem,
    CompoundCommand, CompoundList, IoFileRedirectKind, IoFileRedirectTarget, IoRedirect, Program,
    SeparatorOperator, SimpleCommand, SourceLocation, Word,
};
use brush_parser::word::{
    self, BraceExpressionOrText, Parameter, ParameterExpr, ParameterTransformOp, WordPiece,
    WordPieceWithSource,
};
use brush_parser::{Parser, ParserOptions, SourceSpan, Token};
use serde::Serialize;

const INSPECTION_SCHEMA_VERSION: u8 = 1;
pub(crate) const MAX_SOURCE_BYTES: usize = 32 * 1024;
const MAX_INSPECTION_DEPTH: usize = 32;

/// Brush uses a PEG grammar. Some alternatives can reparse nested terms.
/// Keep the limits measured on 0.5.0-rc.1 even though rc.2 memoizes brace
/// expressions. In the earlier debug build a level cost about 2x for `${`, `$[` and
/// `$((`, 3x for `{` in brace expansion, and 14 to 20x for a subscript. Each
/// open frame weighs about twice the log2 of its factor, and a string whose
/// open frames ever weigh more than this is refused before it is parsed; at
/// the limit a parse takes milliseconds. `$(` and a `(` group do not
/// multiply, but each level recurses: 200 unclosed `$(` in a here-document,
/// 200 groups in an arithmetic expansion or a substring offset, or 4,000 in a
/// command substitution overflow a 2 MiB stack. Each weighs 2, so none nests
/// more than 10 deep.
const MAX_NESTING_WEIGHT: usize = 20;

/// brush-parser recurses once per level of nesting, in grammars no scan here
/// mirrors: its tokenizer, the reserved words, comments and case patterns of
/// its program grammar, and its word and brace grammars. So before any of
/// them runs, a source may hold at most this many of the bytes and reserved
/// words that open a level in one of them: `(`, `[`, `{`, `` ` `` and `!`,
/// and `if`, `while`, `until`, `for`, `case`, `function` and `coproc`. The
/// count never falls, so no quote, comment or pattern hides a level from it,
/// and every string the inspector parses is cut or unquoted from the source,
/// so it holds no more. That bounds the depth of every parse but the
/// arithmetic one, which [`ensure_static_arithmetic_expression`] bounds. Of
/// the 587 distinct system shell scripts measured that fit
/// [`MAX_SOURCE_BYTES`], none holds more than 784.
const MAX_NESTING_DRIVERS: usize = 1024;

/// brush-parser tries `((` as an arithmetic command before a subshell, and
/// its arithmetic grammar reads each `(` token either as a group or as text,
/// so each group still open at a `;` or the end doubles the parse of what
/// follows it: `( ` ×24 took 4.9 s in a debug build and 0.40 s in a release
/// build. A program whose `(` tokens nest deeper than this is refused before
/// it is parsed. With this many open and the rest of [`MAX_SOURCE_BYTES`]
/// filled, a parse took 1.17 s in a debug build and 120 ms in a release build.
const MAX_OPEN_GROUPS: usize = 8;

/// brush-parser parses a `case` item's body twice when the item does not end
/// in `;;` (legal sh), or when anything inside it fails, so each nesting
/// level doubles the parse of the source:
/// `case x in x) ` ×18 closed by `; esac` took 0.66 s in a release build and
/// ×26 over 60 s, far inside the size bound. At that bound, four nested cases
/// and four open `(` took up to 0.46 s in a release build (3.2 s in a debug
/// build), and each one more doubles it.
/// A `case` word followed by a word and then `in`, with newlines allowed
/// between, opens a case wherever it stands, an argument included. That can
/// only over-count: it may refuse a source, never admit one.
/// [`esac_closes_case`] says which `esac` closes one. A source holding more
/// than this many open cases is refused before it is parsed, and open cases
/// plus open `(` stay within [`MAX_OPEN_GROUPS`].
const MAX_OPEN_CASES: usize = 4;

/// Each parse runs on a thread of its own with this much stack. A stack
/// overflow aborts the process, which no `catch_unwind` can stop, so the
/// stack is sized for the deepest parse the bounds allow. On x86-64 Linux
/// the deepest measured needs 18.3 MiB in a debug build (1,024 nested
/// `if … else`) and 5.3 MiB in a release build; the rest is headroom for
/// other targets and compilers, and stays untouched address space.
const PARSER_STACK_BYTES: usize = 64 << 20;

/// A stable, serializable, flattened inventory of a shell command's source.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ShellInspection {
    /// Version of this stable projection.
    pub schema_version: u8,
    /// The exact shell source inspected.
    pub source: String,
    /// Simple commands in source order, without control-flow or pipeline edges.
    pub commands: Vec<InspectedCommand>,
    /// Dynamic shell constructs directly present in this source.
    pub constructs: Vec<InspectedConstruct>,
    /// Human-readable safety facts discovered during inspection.
    pub warnings: Vec<String>,
}

/// One simple shell command or pipeline stage.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InspectedCommand {
    /// Source slice spanning this stage's words and redirect targets, excluding
    /// pipeline/list separators. The inspection root always retains the exact
    /// complete source; a redirect written before the first word may begin just
    /// outside this best-effort stage slice.
    /// A here-document's delimiter and body are not redirect targets here,
    /// so they can fall outside the slice; the body is its redirect's `target`.
    pub source: String,
    /// Statically resolved executable/builtin name, when the node executes one.
    pub program: Option<String>,
    /// Shell words in argv position, before runtime expansion.
    pub argv: Vec<String>,
    /// Redirections attached to this stage.
    pub redirects: Vec<InspectedRedirect>,
    /// Commands delegated to a child program rather than spawned by Brush itself.
    pub descendant_execs: Vec<DescendantExec>,
}

impl InspectedCommand {
    /// Check every argv word against the stage source, including syntax the
    /// flattened inventory omits. Optionally accept a final stderr duplication.
    pub(crate) fn checked_argv(&self, allow_stderr_dup: bool) -> Result<&[String], &'static str> {
        self.match_argv(allow_stderr_dup, false)
    }

    /// Batches of literal arguments may span several lines. Only the gap
    /// between parsed words can contain a continuation. Never rewrite a
    /// quoted value or join words that Brush inspected separately.
    #[cfg(feature = "confine")]
    pub(crate) fn checked_batch_argv(&self) -> Result<&[String], &'static str> {
        self.match_argv(true, true)
    }

    fn match_argv(
        &self,
        allow_stderr_dup: bool,
        continued: bool,
    ) -> Result<&[String], &'static str> {
        let mut words = self.source.as_str();
        for (index, word) in self.argv.iter().enumerate() {
            if continued && index > 0 && words.starts_with([' ', '\t']) {
                while let Some(next) = words.trim_start_matches([' ', '\t']).strip_prefix("\\\n") {
                    words = next;
                }
            }
            words = words
                .trim_start()
                .strip_prefix(word)
                .ok_or("environment assignments and prefix redirects are unsupported")?;
        }
        match words.trim() {
            "" => Ok(&self.argv),
            "2>&1" if allow_stderr_dup => Ok(&self.argv),
            _ => Err("command wrappers may only redirect stderr to stdout (2>&1)"),
        }
    }
}

/// One redirection attached to a command.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InspectedRedirect {
    /// Explicit file descriptor, if one was written.
    pub fd: Option<i32>,
    /// The redirection operation.
    pub operation: RedirectOperation,
    /// The raw target word or descriptor, or inline here-document body.
    pub target: String,
}

/// A redirection operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RedirectOperation {
    /// Read from a file.
    Read,
    /// Write to a file.
    Write,
    /// Append to a file.
    Append,
    /// Open a file for reading and writing.
    ReadWrite,
    /// Write while overriding noclobber.
    Clobber,
    /// Duplicate an input descriptor.
    DuplicateInput,
    /// Duplicate an output descriptor.
    DuplicateOutput,
    /// Supply a here-document whose body Brush expands (an unquoted
    /// delimiter, as in `<<EOF`). Its parameter expansions, substitutions
    /// and arithmetic run with the command; `constructs` lists the
    /// substitutions and arithmetic.
    HereDocument,
    /// Supply a here-document whose body is passed verbatim (a quoted
    /// delimiter, as in `<<'EOF'`). Nothing in the body expands.
    LiteralHereDocument,
    /// Supply a here-string.
    HereString,
    /// Redirect stdout and stderr together.
    OutputAndError,
    /// Append stdout and stderr together.
    AppendOutputAndError,
}

/// A command that an admitted external program can spawn outside Brush's interceptor.
///
/// This inventory makes no guarantee about the child's lifetime. GNU `timeout`
/// without `--foreground` puts the wrapped command in its own process group,
/// so it can outlive the tool's own timeout or cancellation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct DescendantExec {
    /// Statically resolved child program name.
    pub program: String,
    /// Child argv in source form, including the program at index zero.
    pub argv: Vec<String>,
    /// Exact source for the delegating action.
    pub source: String,
    /// Why this is a distinct approval hazard.
    pub reason: String,
}

/// A shell expansion or substitution.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct InspectedConstruct {
    /// The kind of dynamic construct.
    pub kind: ShellConstructKind,
    /// Exact construct source, including delimiters.
    pub source: String,
    /// Construct body without its outer delimiters.
    pub body: String,
    /// Whether the construct occurs inside double quotes or an expanding
    /// here-document body. Either way, its output is not field-split.
    pub quoted: bool,
    /// Recursive command inspection for command substitutions. State-free
    /// arithmetic expansions have no nested command inventory and use `None`.
    pub inspection: Option<Box<ShellInspection>>,
}

/// A dynamic construct recognized in a shell word.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellConstructKind {
    /// `$(...)`.
    CommandSubstitution,
    /// Legacy backquote substitution.
    BackquoteSubstitution,
    /// A state-free `$((...))` or `$[...]` expression. Arithmetic that reads or
    /// mutates shell state is rejected instead of emitting this projection.
    ArithmeticExpansion,
}

/// A fail-closed shell-inspection error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShellInspectionError {
    message: String,
}

impl ShellInspectionError {
    /// Every refusal is built here, so the shell text it quotes is escaped
    /// here, by [`escape_for_message`].
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: escape_for_message(&message.into()),
        }
    }

    /// Return the human-readable refusal reason.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl std::fmt::Display for ShellInspectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ShellInspectionError {}

/// Parse and inspect shell source without evaluating expansions or executing commands.
///
/// # Errors
///
/// Returns an error when the source is malformed, when the inspector cannot
/// statically identify an executable that could run, when arithmetic depends
/// on variables, arrays, assignments, or nested shell expansion, or when a
/// parameter expansion can reinterpret runtime state as shell syntax. Brush
/// builtins that evaluate deferred source (`trap` and `fc`) are refused, as is
/// every `printf -v` form: Brush reparses that option's assignment target, so
/// even an apparently simple target is outside this projection's safe subset.
/// A source past the size or nesting bounds, or that panics the parser, is
/// refused before it is inspected.
pub fn inspect_shell(cmd: &str) -> Result<ShellInspection, ShellInspectionError> {
    contain_parser(|| inspect_shell_at_depth(cmd, 0))
}

/// Known dispatchers and their children for early permission diagnostics, not a complete
/// execution inventory or an authorization decision. Keep `inspect_shell`'s
/// strict contract: xargs can turn input into runtime code or arguments.
#[cfg(any(test, feature = "confine"))]
pub(crate) fn known_delegated_programs(source: &str) -> Vec<String> {
    // Contain the whole walk, including each word parsed after a refusal.
    contain_parser(|| Ok(delegated_programs(source))).unwrap_or_default()
}

/// A native diff3 runs its own diff. Include the helper in the ordinary
/// permission question before any redirect opens. This diagnostic never
/// grants access. An opaque option or program stays with the normal gate.
#[cfg(any(test, feature = "confine"))]
fn diff3_helper(command: &InspectedCommand) -> Option<String> {
    if classification_basename(command.program.as_deref()?) != "diff3" {
        return None;
    }
    let mut words = command
        .argv
        .iter()
        .skip(1)
        .map(|s| literal_shell_word(s).ok());
    let mut helper = String::from("diff");
    let mut operands = 0;
    while let Some(word) = words.next() {
        let word = word?;
        match word.as_str() {
            "--help" | "--version" | "-v" => return None,
            "--" => {
                operands += words.count();
                break;
            }
            "-L" | "--label" => {
                words.next()??;
            }
            "--diff-program" => helper = words.next()??,
            _ if word.starts_with("--diff-program=") => {
                helper = word.strip_prefix("--diff-program=")?.to_owned();
            }
            _ if word.starts_with('-') && word != "-" => {}
            _ => operands += 1,
        }
    }
    (operands == 3 && !helper.is_empty()).then_some(helper)
}

#[cfg(any(test, feature = "confine"))]
fn delegated_programs(source: &str) -> Vec<String> {
    fn collect(inspection: ShellInspection, programs: &mut Vec<String>) {
        for command in inspection.commands {
            if let Some(helper) = diff3_helper(&command) {
                programs.extend(command.program);
                programs.push(helper);
            } else if !command.descendant_execs.is_empty() {
                programs.extend(command.program);
                programs.extend(
                    command
                        .descendant_execs
                        .into_iter()
                        .map(|child| child.program),
                );
            }
        }
        for nested in inspection
            .constructs
            .into_iter()
            .filter_map(|c| c.inspection)
        {
            collect(*nested, programs);
        }
    }
    let mut programs = Vec::new();
    if let Ok(inspection) = inspect_shell(source) {
        collect(inspection, &mut programs);
        return programs;
    }
    if source.len() > MAX_SOURCE_BYTES {
        return programs;
    }
    // Reuse the AST and literal-word parser, never split shell source on pipes
    // or search quoted text for command names. An opaque stage must not hide
    // the inspectable descendants of another stage.
    let options = ParserOptions::default();
    // The inspector's own parse, which bounds nesting first.
    let Ok(ast) = parse_shell_program(source, &options) else {
        return programs;
    };
    let mut nodes = Vec::new();
    if collect_inspection_nodes(&ast, &mut nodes, &mut Vec::new()).is_err() {
        return programs;
    }
    for node in nodes {
        let InspectNode::Simple(simple) = node else {
            continue;
        };
        let Ok(stage) = simple_command_source(simple, source) else {
            continue;
        };
        if let Ok(inspection) = inspect_shell(&stage) {
            collect(inspection, &mut programs);
            continue;
        }
        let Some(program) = simple
            .word_or_name
            .as_ref()
            .and_then(|word| static_shell_word(word, &options).ok())
        else {
            continue;
        };
        if classification_basename(&program) != "xargs" {
            continue;
        }
        let mut words = simple
            .suffix
            .iter()
            .flat_map(|suffix| &suffix.0)
            .filter_map(|item| match item {
                CommandPrefixOrSuffixItem::Word(word)
                | CommandPrefixOrSuffixItem::AssignmentWord(_, word) => Some(word),
                _ => None,
            });
        while let Some(word) = words.next() {
            let Ok(mut child) = static_shell_word(word, &options) else {
                break;
            };
            // These switches do not replace the child name. Other option
            // grammars (especially -I) stay opaque rather than guessing.
            if matches!(child.as_str(), "-0" | "--null" | "-r" | "--no-run-if-empty") {
                continue;
            }
            if child == "--" {
                let Some(word) = words.next() else { break };
                let Ok(literal) = static_shell_word(word, &options) else {
                    break;
                };
                child = literal;
            } else if child.starts_with('-') {
                break;
            }
            if !child.is_empty() {
                programs.push(program);
                programs.push(child);
            }
            break;
        }
    }
    programs
}

/// Run `parse` on a thread with [`PARSER_STACK_BYTES`] of stack, so no
/// source within the inspector's bounds can overflow the caller's stack, and
/// refuse a source that panics brush-parser rather than unwind into the
/// caller. Older parser versions panicked for some malformed expansions.
/// Under `panic = "abort"` the process aborts instead, so nothing runs
/// either way.
pub(crate) fn contain_parser<T: Send>(
    parse: impl FnOnce() -> Result<T, ShellInspectionError> + Send,
) -> Result<T, ShellInspectionError> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(PARSER_STACK_BYTES)
            .spawn_scoped(scope, parse)
            .map_err(|error| {
                ShellInspectionError::new(format!(
                    "cannot start a thread to parse the shell source: {error}"
                ))
            })?
            .join()
            .unwrap_or_else(|_| {
                Err(ShellInspectionError::new(
                    "the shell parser panicked on this source, so it cannot be inspected",
                ))
            })
    })
}

/// Resolve exactly one literal argument with the inspector's existing word
/// parser, without classifying that argument as an executable (e.g. `o/r`).
///
/// # Errors
/// Rejects multiple words, shell syntax, globbing and runtime expansion.
pub fn literal_shell_word(source: &str) -> Result<String, ShellInspectionError> {
    contain_parser(|| {
        let probe = format!("literal-word-probe {source}");
        let inspection = inspect_shell_at_depth(&probe, 0)?;
        let command = inspection
            .commands
            .first()
            .ok_or_else(|| ShellInspectionError::new("missing literal word"))?;
        if inspection.commands.len() != 1
            || !inspection.constructs.is_empty()
            || command.source != probe
            || command.argv.len() != 2
            || command.argv[1] != source
            || !command.redirects.is_empty()
        {
            return Err(ShellInspectionError::new(
                "expected exactly one literal argument",
            ));
        }
        static_shell_word(
            &Word {
                value: source.to_owned(),
                loc: None,
            },
            &ParserOptions::default(),
        )
    })
}

fn inspect_shell_at_depth(
    source: &str,
    depth: usize,
) -> Result<ShellInspection, ShellInspectionError> {
    ensure_parse_is_bounded(source)?;
    if depth > MAX_INSPECTION_DEPTH {
        return Err(ShellInspectionError::new(format!(
            "shell inspection exceeded the maximum nesting depth of {MAX_INSPECTION_DEPTH}"
        )));
    }

    let options = ParserOptions::default();
    let program = parse_shell_program(source, &options)?;
    let mut nodes = Vec::new();
    let mut control_warnings = Vec::new();
    collect_inspection_nodes(&program, &mut nodes, &mut control_warnings)?;
    refuse_untiled_tokens(source, &here_document_tags(&nodes), &options, depth)?;

    let mut constructs = Vec::new();
    let mut warnings = control_warnings;
    let mut commands = Vec::new();
    for node in nodes {
        match node {
            InspectNode::ControlWord(word) => {
                inspect_word_constructs(
                    word,
                    true,
                    &options,
                    depth,
                    &mut constructs,
                    &mut warnings,
                )?;
            }
            InspectNode::Simple(simple) => {
                let stage_source = simple_command_source(simple, source)?;
                commands.push(inspect_simple_command(
                    simple,
                    stage_source,
                    source,
                    &options,
                    depth,
                    &mut constructs,
                    &mut warnings,
                )?);
            }
        }
    }

    // Warnings and descendant reasons quote shell text, and leave the
    // inspector here, so they are escaped here, as refusals are.
    for child in commands
        .iter_mut()
        .flat_map(|command| &mut command.descendant_execs)
    {
        child.reason = escape_for_message(&child.reason);
    }
    Ok(ShellInspection {
        schema_version: INSPECTION_SCHEMA_VERSION,
        source: source.to_string(),
        commands,
        constructs,
        warnings: warnings
            .iter()
            .map(|warning| escape_for_message(warning))
            .collect(),
    })
}

/// Refuse a source too long, or holding too many nesting drivers (see
/// [`MAX_NESTING_DRIVERS`]), to parse. Callers run it before tokenizing.
pub(crate) fn ensure_parse_is_bounded(source: &str) -> Result<(), ShellInspectionError> {
    if source.len() > MAX_SOURCE_BYTES {
        return Err(ShellInspectionError::new(format!(
            "shell inspection source exceeds the {MAX_SOURCE_BYTES}-byte limit"
        )));
    }
    // A line continuation can join a reserved word.
    let joined = source.replace("\\\n", "");
    let reserved = joined
        .split(|c: char| !c.is_ascii_lowercase())
        .filter(|word| {
            matches!(
                *word,
                "if" | "while" | "until" | "for" | "case" | "function" | "coproc"
            )
        })
        .count();
    let drivers = reserved
        + joined
            .bytes()
            .filter(|byte| b"([{`!".contains(byte))
            .count();
    if drivers > MAX_NESTING_DRIVERS {
        return Err(ShellInspectionError::new(format!(
            "shell source holds more than {MAX_NESTING_DRIVERS} of the characters and words \
             that open groups, expansions or compound commands, too many to parse safely"
        )));
    }
    Ok(())
}

/// Bound the nesting of the tokens of `source` before brush-parser parses
/// it: the nesting of `(` tokens (see [`MAX_OPEN_GROUPS`]), the number of
/// `case` commands open at once (see [`MAX_OPEN_CASES`]) and their joint
/// bound, and the arithmetic nesting of array indexes. Every source that
/// reaches a parser passes through this first.
pub(crate) fn ensure_nesting_is_bounded(
    source: &str,
    options: &ParserOptions,
) -> Result<(), ShellInspectionError> {
    let tokens = brush_parser::tokenize_str_with_options(source, &options.tokenizer_options())
        .unwrap_or_default();
    let mut groups = 0_usize;
    // The `(` depth at which each open case began. An `esac` closes a case
    // only at that depth: inside a later `(`, `((` or `a=(`, brush-parser
    // reads `esac` as a word.
    let mut cases = Vec::new();
    // A pattern starts right after a counted case's `in`, and right after
    // `;;`, `;&` or `;;&` while a case is open. Every `(` counts, a pattern's
    // leading `(` included, and the pattern's `)` closes only that `(`, so
    // neither a pattern nor a stray `in` can hide an open group.
    let mut pattern = false;
    let mut pattern_paren = false;
    let mut case_in = None;
    for (position, token) in tokens.iter().enumerate() {
        match token {
            Token::Operator(operator, _) if operator == "(" => {
                pattern_paren |= pattern;
                groups += 1;
                if groups > MAX_OPEN_GROUPS {
                    return Err(ShellInspectionError::new(format!(
                        "shell source nests `(` more than {MAX_OPEN_GROUPS} deep, too deep to \
                         parse in bounded time"
                    )));
                }
                if cases.len() + groups > MAX_OPEN_GROUPS {
                    return Err(ShellInspectionError::new(format!(
                        "shell source nests `case` and `(` more than {MAX_OPEN_GROUPS} \
                         deep, too deep to parse in bounded time"
                    )));
                }
            }
            Token::Operator(operator, _) if operator == ")" => {
                if !pattern || pattern_paren {
                    groups = groups.saturating_sub(1);
                }
                pattern = false;
                pattern_paren = false;
            }
            Token::Operator(operator, _)
                if !cases.is_empty() && matches!(operator.as_str(), ";;" | ";&" | ";;&") =>
            {
                pattern = true;
                pattern_paren = false;
            }
            Token::Word(text, _) if !is_here_document_body(&tokens, position) => {
                ensure_index_nesting_is_bounded(text)?;
                // A `case` word followed by a word and then `in`, after any
                // newlines, opens a case wherever it stands, an argument
                // included. That can only over-count: it may refuse a source,
                // never admit one. A `case` with no such `in` (`echo case`, a
                // driver-budget probe) opens nothing.
                if text == "case" && matches!(tokens.get(position + 1), Some(Token::Word(_, _))) {
                    let keyword = tokens[position + 2..]
                        .iter()
                        .position(|token| !matches!(token, Token::Operator(o, _) if o == "\n"))
                        .map(|offset| position + 2 + offset)
                        .filter(|&at| matches!(&tokens[at], Token::Word(w, _) if w == "in"));
                    if keyword.is_some() {
                        cases.push(groups);
                        case_in = keyword;
                        if cases.len() > MAX_OPEN_CASES {
                            return Err(ShellInspectionError::new(format!(
                                "shell source holds more than {MAX_OPEN_CASES} nested `case`, \
                                 too many to parse in bounded time"
                            )));
                        }
                        if cases.len() + groups > MAX_OPEN_GROUPS {
                            return Err(ShellInspectionError::new(format!(
                                "shell source nests `case` and `(` more than {MAX_OPEN_GROUPS} \
                                 deep, too deep to parse in bounded time"
                            )));
                        }
                    }
                }
                if text == "esac"
                    && cases.last() == Some(&groups)
                    && esac_closes_case(&tokens, position, pattern)
                {
                    cases.pop();
                    pattern = false;
                    pattern_paren = false;
                }
                if case_in == Some(position) {
                    pattern = true;
                    pattern_paren = false;
                    case_in = None;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Parse `source` as a program. While doing so brush-parser parses one kind
/// of word further, an assignment to an array element, whose index it reads
/// as arithmetic; that index's nesting is bounded first, and so is the
/// nesting of `(` tokens (see [`MAX_OPEN_GROUPS`]), and the number of `case`
/// commands open at once (see [`MAX_OPEN_CASES`]).
pub(crate) fn parse_shell_program(
    source: &str,
    options: &ParserOptions,
) -> Result<Program, ShellInspectionError> {
    ensure_nesting_is_bounded(source, options)?;
    Parser::new(std::io::Cursor::new(source.as_bytes()), options)
        .parse_program()
        .map_err(|error| ShellInspectionError::new(format!("malformed shell syntax: {error}")))
}

/// Whether the `esac` at `position` ends the innermost open case, at the `(`
/// depth that case began. brush-parser reads `esac` as a plain word wherever
/// a word fits: as a pattern (`esac)`, `x|esac)`), as an argument after a
/// process substitution (`: <(x) esac`), as a redirection target, or as a
/// `[[` operand after a newline. So in a pattern an `esac` ends the case only
/// with no `)` or `|` after it, and elsewhere only right after `;` or `&`, or
/// after newlines that follow `;`, `&`, `)` or a word other than `!`, `[[`
/// and `coproc`: after `coproc` a newline opens a coprocess name, and
/// brush-parser reads an `esac` there as that name, closing no case. A case
/// that ends some other way, as in `fi esac`, stays counted as open, which
/// can only refuse more.
fn esac_closes_case(tokens: &[Token], position: usize, pattern: bool) -> bool {
    let operator = |token: Option<&Token>, set: &[&str]| matches!(token, Some(Token::Operator(o, _)) if set.contains(&o.as_str()));
    if pattern {
        return !operator(tokens.get(position + 1), &[")", "|"]);
    }
    let previous = tokens[..position].last();
    let before_newlines = tokens[..position]
        .iter()
        .rfind(|token| !operator(Some(token), &["\n"]));
    operator(previous, &[";", "&"])
        || (operator(previous, &["\n"])
            && match before_newlines {
                Some(Token::Word(word, _)) => !matches!(word.as_str(), "!" | "[[" | "coproc"),
                other => operator(other, &[";", "&", ")"]),
            })
}

/// Bound the nesting of the array index that `text` starts with, as in
/// `a[…]=1`, before brush-parser reads that index as arithmetic.
fn ensure_index_nesting_is_bounded(text: &str) -> Result<(), ShellInspectionError> {
    let index = text.trim_start_matches(|c: char| c == '_' || c.is_ascii_alphanumeric());
    if index.len() < text.len() && index.starts_with('[') {
        ensure_text_nesting_is_bounded(index, Reading::Index)?;
    }
    Ok(())
}

/// A word before an empty token is a here-document body before its end tag.
fn is_here_document_body(tokens: &[Token], position: usize) -> bool {
    tokens
        .get(position + 1)
        .map(Token::location)
        .is_some_and(|next| next.start.byte_offset == next.end.byte_offset)
}

/// How brush-parser reads the text it is about to parse.
#[derive(Clone, Copy)]
enum Reading {
    /// A shell word: quotes delimit text. The word grammar never nests `{`.
    Word,
    /// A word that brace expansion reads too, where `{` nests.
    Braces,
    /// A here-document body or a parameter operand: top-level quotes are text.
    HereDocument,
    /// An assignment's array index, from its `[` to the `]` that closes it:
    /// `[` opens a subscript and `(` a group.
    Index,
}

/// Refuse `text` before brush-parser parses it if its nesting could make the
/// parse exponential or too deep (see [`MAX_NESTING_WEIGHT`]). Where the
/// scan pairs a quote differently from brush-parser, the count can only
/// rise, because the scan relies on four things:
/// - quotes hide no opener: `${`, `$(`, `$((` and `$[` always count, and `[`,
///   `(` or `{` counts wherever the reading or any open frame is a context
///   where brush-parser nests it;
/// - a closer closes only the innermost frame, so an open quote stops every
///   closer from closing a frame opened outside it;
/// - a backslash skips the next byte except in single quotes, and where
///   brush-parser reads that byte as text instead, it opens nothing;
/// - brush-parser reads a construct it cannot parse again as text. Outside
///   double quotes its quotes then pair as before, but inside them a quote
///   can end the double quotes early, so a closer the scan pairs can be
///   quoted text: once a quote opens inside a construct inside double
///   quotes, nothing closes;
/// - in a command substitution, a `#` that starts a word starts a comment,
///   where nothing closes until the line ends, and a here-document's body
///   hides closers too, so after a `<<` nothing closes. Each `$(echo # )`
///   line in a here-document stays open, and once 1,024 of them made a
///   parse take seconds.
fn ensure_text_nesting_is_bounded(
    text: &str,
    reading: Reading,
) -> Result<(), ShellInspectionError> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Frame {
        /// Single quotes, where a backslash is literal.
        Single,
        /// ANSI-C quotes or backquotes.
        Quote,
        /// Double quotes, and the top level of a here-document body.
        Double,
        /// `${…}`.
        Parameter,
        /// `$(…)` and the groups in it.
        Command,
        /// `$((…))`, `$[…]`, a subscript and the groups in them.
        Arithmetic,
        /// `{…}`, and the top level of a word.
        Brace,
    }
    use Frame::{Arithmetic, Brace, Command, Double, Parameter, Quote, Single};

    let base = match reading {
        Reading::Word | Reading::Braces => Brace,
        Reading::HereDocument => Double,
        Reading::Index => Arithmetic,
    };
    // A `{` frame still opens in a word, so its `}` cannot close a `${`.
    let brace_weight = if matches!(reading, Reading::Braces) {
        3
    } else {
        0
    };
    let bytes = text.as_bytes();
    // Each open frame, with the byte that closes it and its weight.
    let mut open: Vec<(Frame, u8, usize)> = Vec::new();
    let (mut weight, mut index, mut closing, mut comment) = (0, 0, true, false);
    while let Some(&byte) = bytes.get(index) {
        let next = bytes.get(index + 1).copied();
        let context = open.last().map_or(base, |&(frame, ..)| frame);
        index += 1;
        if byte == b'\\' && context != Single {
            index += 1;
            continue;
        }
        if context == Command {
            match (byte, next) {
                (b'#', _)
                    if matches!(
                        bytes.get(index.wrapping_sub(2)),
                        Some(b' ' | b'\t' | b'\n' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>')
                    ) =>
                {
                    comment = true;
                }
                (b'\n', _) => comment = false,
                // `<<` or `<<-`, not a `<<<` here-string.
                (b'<', Some(b'<'))
                    if bytes.get(index + 1) != Some(&b'<')
                        && bytes.get(index.wrapping_sub(2)) != Some(&b'<') =>
                {
                    closing = false;
                }
                _ => {}
            }
        }
        if let Some(&(_, close, frame_weight)) = open.last() {
            if closing && !comment && byte == close {
                open.pop();
                weight -= frame_weight;
                if open.is_empty() && matches!(reading, Reading::Index) {
                    break;
                }
                continue;
            }
        }
        let within = |frames: &[Frame]| {
            frames.contains(&base) || open.iter().any(|(frame, ..)| frames.contains(frame))
        };
        let code = matches!(context, Parameter | Command | Arithmetic | Brace);
        // (frame, closing byte, weight, opener length)
        let opened = match (byte, next) {
            (b'$', Some(b'{')) => Some((Parameter, b'}', 2, 2)),
            // Its second `(` opens a group, which carries the weight.
            (b'$', Some(b'(')) if bytes.get(index + 1) == Some(&b'(') => {
                Some((Arithmetic, b')', 0, 2))
            }
            (b'$', Some(b'(')) => Some((Command, b')', 2, 2)),
            (b'$', Some(b'[')) => Some((Arithmetic, b']', 2, 2)),
            (b'$', Some(b'\'')) if code => Some((Quote, b'\'', 0, 2)),
            (b'$', Some(b'"')) if code => Some((Double, b'"', 0, 2)),
            (b'\'', _) if code => Some((Single, b'\'', 0, 1)),
            (b'"', _) if code => Some((Double, b'"', 0, 1)),
            (b'`', _) if !matches!(context, Single | Quote) => Some((Quote, b'`', 0, 1)),
            (b'[', _) if within(&[Parameter, Arithmetic]) => Some((Arithmetic, b']', 8, 1)),
            // A parameter's substring offset and length are arithmetic.
            (b'(', _) if within(&[Parameter, Arithmetic]) => Some((Arithmetic, b')', 2, 1)),
            (b'(', _) if within(&[Command]) => Some((Command, b')', 2, 1)),
            (b'{', _) if within(&[Brace]) => Some((Brace, b'}', brace_weight, 1)),
            _ => None,
        };
        if let Some((frame, close, frame_weight, length)) = opened {
            // A quote, not a backquote, opening inside double quotes.
            if matches!(frame, Single | Quote | Double)
                && close != b'`'
                && open.iter().any(|&(f, ..)| f == Double)
            {
                closing = false;
            }
            index += length - 1;
            open.push((frame, close, frame_weight));
            weight += frame_weight;
            if weight > MAX_NESTING_WEIGHT {
                return Err(ShellInspectionError::new(
                    "shell syntax nests too deeply to inspect in bounded time; assign an inner \
                     value to a variable first",
                ));
            }
        }
    }
    Ok(())
}

enum InspectNode<'a> {
    ControlWord(&'a Word),
    Simple(&'a SimpleCommand),
}

fn collect_inspection_nodes<'a>(
    program: &'a brush_parser::ast::Program,
    nodes: &mut Vec<InspectNode<'a>>,
    warnings: &mut Vec<String>,
) -> Result<(), ShellInspectionError> {
    for complete_command in &program.complete_commands {
        collect_compound_list(complete_command, nodes, warnings)?;
    }
    Ok(())
}

fn collect_compound_list<'a>(
    list: &'a CompoundList,
    nodes: &mut Vec<InspectNode<'a>>,
    warnings: &mut Vec<String>,
) -> Result<(), ShellInspectionError> {
    for item in &list.0 {
        if !item.0.additional.is_empty() {
            push_warning_once(
                warnings,
                "`&&`/`||` conditional relationship is retained in exact `source` but is not \
                 encoded in the flattened command inventory",
            );
        }
        collect_pipeline_nodes(&item.0.first, nodes, warnings)?;
        for additional in &item.0.additional {
            match additional {
                AndOr::And(pipeline) | AndOr::Or(pipeline) => {
                    collect_pipeline_nodes(pipeline, nodes, warnings)?;
                }
            }
        }
        if matches!(item.1, SeparatorOperator::Async) {
            push_warning_once(
                warnings,
                "`&` background lifecycle is retained in exact `source` but is not encoded in \
                 the flattened command inventory",
            );
        }
    }
    Ok(())
}

fn collect_pipeline_nodes<'a>(
    pipeline: &'a brush_parser::ast::Pipeline,
    nodes: &mut Vec<InspectNode<'a>>,
    warnings: &mut Vec<String>,
) -> Result<(), ShellInspectionError> {
    if pipeline.seq.len() > 1 {
        push_warning_once(
            warnings,
            "`|` pipeline topology is retained in exact `source` but is not encoded as edges in \
             the flattened command inventory",
        );
    }
    if pipeline.bang {
        push_warning_once(
            warnings,
            "`!` status negation is retained in exact `source` but is not encoded in the \
             flattened command inventory",
        );
    }
    if pipeline.timed.is_some() {
        push_warning_once(
            warnings,
            "`time` pipeline modifier is retained in exact `source` but is not encoded in the \
             flattened command inventory",
        );
    }
    for command in &pipeline.seq {
        match command {
            Command::Simple(simple) => nodes.push(InspectNode::Simple(simple)),
            Command::Compound(CompoundCommand::ForClause(for_clause), redirects) => {
                if redirects
                    .as_ref()
                    .is_some_and(|redirects| !redirects.0.is_empty())
                {
                    return Err(ShellInspectionError::new(
                        "redirections on a for loop are not yet represented by the stable inspection projection",
                    ));
                }
                if let Some(values) = &for_clause.values {
                    nodes.extend(values.iter().map(InspectNode::ControlWord));
                }
                warnings.push(format!(
                    "for-loop over `{}` is represented as a flattened control-flow projection; \
                     its value expansions are inspected before its body commands",
                    for_clause.variable_name
                ));
                collect_compound_list(&for_clause.body.list, nodes, warnings)?;
            }
            Command::Compound(CompoundCommand::ExtendedTest(_), _) => {
                return Err(ShellInspectionError::new(
                    "extended test commands are not yet represented by the stable inspection projection",
                ));
            }
            Command::Compound(_, _) => {
                return Err(ShellInspectionError::new(
                    "compound shell commands are not yet represented by the stable inspection projection",
                ));
            }
            Command::Function(_) => {
                return Err(ShellInspectionError::new(
                    "shell function definitions are not yet represented by the stable inspection projection",
                ));
            }
        }
    }
    Ok(())
}

fn push_warning_once(warnings: &mut Vec<String>, warning: &str) {
    if !warnings.iter().any(|existing| existing == warning) {
        warnings.push(warning.to_string());
    }
}

fn simple_command_source(
    simple: &SimpleCommand,
    source: &str,
) -> Result<String, ShellInspectionError> {
    let mut start = usize::MAX;
    let mut end = 0_usize;
    let mut include = |word: &Word| {
        if let Some(span) = word.location() {
            start = start.min(span.start.byte_offset);
            end = end.max(span.end.byte_offset);
        }
    };
    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            include_item_words(item, &mut include);
        }
    }
    if let Some(word) = &simple.word_or_name {
        include(word);
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            include_item_words(item, &mut include);
        }
    }
    if start == usize::MAX || end < start {
        return Err(ShellInspectionError::new(
            "simple command has no complete source location",
        ));
    }
    Ok(slice_byte_range(source, start, end)?.to_string())
}

fn include_item_words(item: &CommandPrefixOrSuffixItem, include: &mut impl FnMut(&Word)) {
    match item {
        CommandPrefixOrSuffixItem::Word(word)
        | CommandPrefixOrSuffixItem::AssignmentWord(_, word) => include(word),
        CommandPrefixOrSuffixItem::IoRedirect(redirect) => match redirect {
            IoRedirect::File(_, _, target) => match target {
                IoFileRedirectTarget::Filename(word) | IoFileRedirectTarget::Duplicate(word) => {
                    include(word)
                }
                IoFileRedirectTarget::Fd(_) | IoFileRedirectTarget::ProcessSubstitution(_, _) => {}
            },
            IoRedirect::HereString(_, word) | IoRedirect::OutputAndError(word, _) => include(word),
            IoRedirect::HereDocument(_, _) => {}
        },
        CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => {}
    }
}

fn slice_byte_range(source: &str, start: usize, end: usize) -> Result<&str, ShellInspectionError> {
    if start > end {
        return Err(ShellInspectionError::new(
            "parser returned an inverted source span",
        ));
    }
    if start > source.len() {
        return Err(ShellInspectionError::new(
            "parser returned a source-span start outside the command",
        ));
    }
    if end > source.len() {
        return Err(ShellInspectionError::new(
            "parser returned a source-span end outside the command",
        ));
    }
    source.get(start..end).ok_or_else(|| {
        ShellInspectionError::new("parser returned a source span that is not a UTF-8 boundary")
    })
}

#[allow(clippy::too_many_arguments)]
fn inspect_simple_command(
    simple: &SimpleCommand,
    stage_source: String,
    containing_source: &str,
    options: &ParserOptions,
    depth: usize,
    constructs: &mut Vec<InspectedConstruct>,
    warnings: &mut Vec<String>,
) -> Result<InspectedCommand, ShellInspectionError> {
    let mut argv = Vec::new();
    let mut argv_words = Vec::new();
    let mut redirects = Vec::new();

    if let Some(prefix) = &simple.prefix {
        for item in &prefix.0 {
            inspect_non_argv_item(
                item,
                containing_source,
                options,
                depth,
                constructs,
                warnings,
                &mut redirects,
            )?;
        }
    }

    let resolved_program = if let Some(command_word) = &simple.word_or_name {
        inspect_word_constructs(command_word, true, options, depth, constructs, warnings)?;
        let resolved = static_shell_word(command_word, options).map_err(|reason| {
            ShellInspectionError::new(format!(
                "dynamic executable name `{}` cannot be approved statically: {reason}",
                command_word.value
            ))
        })?;
        argv.push(command_word.value.clone());
        argv_words.push(command_word);
        Some(resolved)
    } else {
        None
    };
    if let Some((program, reason)) = resolved_program
        .as_deref()
        .filter(|program| !is_timeout_program(program))
        .and_then(|program| unprojectable_program_reason(program).map(|reason| (program, reason)))
    {
        return Err(ShellInspectionError::new(format!(
            "`{program}` cannot be projected statically: {reason}; submit the delegated command \
             directly when possible"
        )));
    }
    if let Some(suffix) = &simple.suffix {
        for item in &suffix.0 {
            match item {
                CommandPrefixOrSuffixItem::Word(word)
                | CommandPrefixOrSuffixItem::AssignmentWord(_, word) => {
                    inspect_word_constructs(word, true, options, depth, constructs, warnings)?;
                    // Brush reads a suffix `name[i]=v` as an assignment for
                    // its declaration builtins: these five, and `builtin`,
                    // refused above. An empty alias would make any suffix
                    // one, so `alias` is refused above too.
                    if matches!(
                        resolved_program.as_deref(),
                        Some("declare" | "typeset" | "local" | "readonly" | "export")
                    ) {
                        ensure_declared_index_is_static(item, word, options)?;
                    }
                    argv.push(word.value.clone());
                    argv_words.push(word);
                }
                CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
                    redirects.push(inspect_redirect(
                        redirect,
                        containing_source,
                        options,
                        depth,
                        constructs,
                        warnings,
                    )?);
                }
                CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => {
                    return Err(ShellInspectionError::new(
                        "process substitution is not yet represented by the stable inspection projection",
                    ));
                }
            }
        }
    }

    if resolved_program.as_deref() == Some("printf") {
        ensure_brush_printf_is_projectable(&argv_words, options)?;
    }

    let descendant_execs = if resolved_program.as_deref().is_some_and(is_find_program) {
        inspect_find_descendants(&argv_words, containing_source, options, warnings)?
    } else if resolved_program.as_deref().is_some_and(is_timeout_program) {
        inspect_timeout_descendants(&argv_words, containing_source, options, warnings)?
    } else {
        Vec::new()
    };

    Ok(InspectedCommand {
        source: stage_source,
        program: resolved_program,
        argv,
        redirects,
        descendant_execs,
    })
}

fn inspect_non_argv_item(
    item: &CommandPrefixOrSuffixItem,
    source: &str,
    options: &ParserOptions,
    depth: usize,
    constructs: &mut Vec<InspectedConstruct>,
    warnings: &mut Vec<String>,
    redirects: &mut Vec<InspectedRedirect>,
) -> Result<(), ShellInspectionError> {
    match item {
        CommandPrefixOrSuffixItem::Word(word) => {
            inspect_word_constructs(word, true, options, depth, constructs, warnings)
        }
        // Brush brace-expands an array's index and unkeyed elements, but not
        // the value of a scalar assignment. Keyed elements are checked too.
        CommandPrefixOrSuffixItem::AssignmentWord(assignment, word) => {
            let braces = !matches!(
                (&assignment.name, &assignment.value),
                (AssignmentName::VariableName(_), AssignmentValue::Scalar(_))
            );
            inspect_word_constructs(word, braces, options, depth, constructs, warnings)?;
            ensure_assignment_index_is_static(&assignment.name)
        }
        CommandPrefixOrSuffixItem::IoRedirect(redirect) => {
            redirects.push(inspect_redirect(
                redirect, source, options, depth, constructs, warnings,
            )?);
            Ok(())
        }
        CommandPrefixOrSuffixItem::ProcessSubstitution(_, _) => Err(ShellInspectionError::new(
            "process substitution is not yet represented by the stable inspection projection",
        )),
    }
}

/// Brush expands an assigned element's index as a word, then evaluates the
/// result as arithmetic, which expands it again, braces included. So the
/// index must be static arithmetic, as a `${a[…]}` subscript must, and hold
/// no `~`: the first expansion turns `~0`, `~+0` or `~-0` into the working
/// directory, and the second runs any `$(…)` in its name.
fn ensure_assignment_index_is_static(name: &AssignmentName) -> Result<(), ShellInspectionError> {
    match name {
        AssignmentName::ArrayElementName(_, index) if index.contains('~') => {
            Err(ShellInspectionError::new(
                "array subscript in an assignment cannot contain `~`: Brush can expand it to the \
                 working directory, then expand that path again as arithmetic",
            ))
        }
        AssignmentName::ArrayElementName(_, index) => {
            ensure_static_arithmetic_expression(index, "array subscript in an assignment")
        }
        AssignmentName::VariableName(_) => Ok(()),
    }
}

/// Checks a declaration builtin's argument that assigns an array element.
/// Brush assigns only an assignment word, but bash's `declare`, `typeset`
/// and `local` also assign a quoted word that reads `name[i]=v`, as in
/// `declare 'a[$i]=1'`, and evaluate its index as arithmetic. A word that
/// only expansion resolves, as in `declare "$x"` or a brace expansion, is
/// not checked, though bash would evaluate that too.
fn ensure_declared_index_is_static(
    item: &CommandPrefixOrSuffixItem,
    word: &Word,
    options: &ParserOptions,
) -> Result<(), ShellInspectionError> {
    if let CommandPrefixOrSuffixItem::AssignmentWord(assignment, _) = item {
        return ensure_assignment_index_is_static(&assignment.name);
    }
    let Ok(value) = static_shell_word(word, options) else {
        return Ok(());
    };
    // Quotes hid this index from the word's scan.
    ensure_index_nesting_is_bounded(&value)?;
    match word::parse_scalar_assignment(&value, options) {
        Ok(assignment) => ensure_assignment_index_is_static(&assignment.name),
        Err(_) => Ok(()),
    }
}

fn inspect_redirect(
    redirect: &IoRedirect,
    source: &str,
    options: &ParserOptions,
    depth: usize,
    constructs: &mut Vec<InspectedConstruct>,
    warnings: &mut Vec<String>,
) -> Result<InspectedRedirect, ShellInspectionError> {
    match redirect {
        IoRedirect::File(fd, kind, target) => {
            let operation = match kind {
                IoFileRedirectKind::Read => RedirectOperation::Read,
                IoFileRedirectKind::Write => RedirectOperation::Write,
                IoFileRedirectKind::Append => RedirectOperation::Append,
                IoFileRedirectKind::ReadAndWrite => RedirectOperation::ReadWrite,
                IoFileRedirectKind::Clobber => RedirectOperation::Clobber,
                IoFileRedirectKind::DuplicateInput => RedirectOperation::DuplicateInput,
                IoFileRedirectKind::DuplicateOutput => RedirectOperation::DuplicateOutput,
            };
            let target = match target {
                IoFileRedirectTarget::Filename(word) | IoFileRedirectTarget::Duplicate(word) => {
                    inspect_word_constructs(word, true, options, depth, constructs, warnings)?;
                    word.value.clone()
                }
                IoFileRedirectTarget::Fd(descriptor) => descriptor.to_string(),
                IoFileRedirectTarget::ProcessSubstitution(_, _) => {
                    return Err(ShellInspectionError::new(
                        "process substitution in a redirection is not yet represented by the stable inspection projection",
                    ));
                }
            };
            Ok(InspectedRedirect {
                fd: *fd,
                operation,
                target,
            })
        }
        IoRedirect::HereDocument(fd, document) => {
            // Keep the delimiter grammar independent of the selected shell.
            // Brush rc.2 agrees with sh on more quoted tags than rc.1 did.
            // That does not make an arbitrary delimiter a plain word.
            if !is_plain_here_document_tag(&document.here_end, source) {
                let tag = &document.here_end;
                let written = source_between_words(tag, tag, source)
                    .map_or_else(String::new, |written| format!(" `{written}`"));
                return Err(ShellInspectionError::new(format!(
                    "here-document delimiter{written} is not a plain word, the only delimiter \
                     the inspector accepts"
                )));
            }
            let operation = if document.requires_expansion {
                // The parser now folds line continuations. Check the original
                // body as well so its normalized rendering cannot hide a join.
                let span = document.doc.location().ok_or_else(|| {
                    ShellInspectionError::new(
                        "cannot inspect expanding here-document: missing source span",
                    )
                })?;
                let raw = slice_byte_range(source, span.start.byte_offset, span.end.byte_offset)?;
                if raw.contains("\\\n") || document.doc.value.contains("\\\n") {
                    return Err(ShellInspectionError::new(
                        "cannot inspect expanding here-document: a backslash-newline joins source lines",
                    ));
                }
                // Heredoc quotes are literal characters, unlike argv words.
                // Reuse the same parser as Brush's basic heredoc expansion;
                // quoted delimiters leave the entire body opaque.
                ensure_text_nesting_is_bounded(&document.doc.value, Reading::HereDocument)?;
                let pieces =
                    word::parse_heredoc(&document.doc.value, options).map_err(|error| {
                        ShellInspectionError::new(format!(
                            "cannot inspect expanding here-document: {error}"
                        ))
                    })?;
                inspect_word_pieces(
                    &document.doc.value,
                    &pieces,
                    true,
                    false,
                    depth,
                    constructs,
                    warnings,
                )?;
                RedirectOperation::HereDocument
            } else {
                RedirectOperation::LiteralHereDocument
            };
            Ok(InspectedRedirect {
                fd: *fd,
                operation,
                target: document.doc.value.clone(),
            })
        }
        IoRedirect::HereString(fd, word) => {
            inspect_word_constructs(word, false, options, depth, constructs, warnings)?;
            Ok(InspectedRedirect {
                fd: *fd,
                operation: RedirectOperation::HereString,
                target: word.value.clone(),
            })
        }
        IoRedirect::OutputAndError(word, append) => {
            inspect_word_constructs(word, true, options, depth, constructs, warnings)?;
            Ok(InspectedRedirect {
                fd: None,
                operation: if *append {
                    RedirectOperation::AppendOutputAndError
                } else {
                    RedirectOperation::OutputAndError
                },
                target: word.value.clone(),
            })
        }
    }
}

/// `braces` is false where Brush does not brace-expand the word: the value
/// of a scalar assignment, and a here-string.
fn inspect_word_constructs(
    word: &Word,
    braces: bool,
    options: &ParserOptions,
    depth: usize,
    constructs: &mut Vec<InspectedConstruct>,
    warnings: &mut Vec<String>,
) -> Result<(), ShellInspectionError> {
    let pieces = parse_word(&word.value, options)?;
    inspect_word_pieces(
        &word.value,
        &pieces,
        false,
        braces,
        depth,
        constructs,
        warnings,
    )?;
    if braces {
        check_brace_increment(&pieces, options)?;
        ensure_brace_expansion_is_inert(&word.value, options)?;
    }
    Ok(())
}

/// Brush brace-expands a word and parses each result again as a word of its
/// own, so a `$` copied into a result can complete syntax the source never
/// held: `${{payload@P,y}}` yields `${payload@P}`. The word is safe only
/// when every piece is copied whole: text without a `$`, quoted text, or a
/// plain variable read. A word the brace parser rejects is treated as
/// holding a brace expression, and a word the word parser rejects is
/// refused.
fn ensure_brace_expansion_is_inert(
    word: &str,
    options: &ParserOptions,
) -> Result<(), ShellInspectionError> {
    if !word.contains(['$', '`']) || !may_contain_brace_expansion(word) {
        return Ok(());
    }
    ensure_text_nesting_is_bounded(word, Reading::Braces)?;
    let has_expression = word::parse_brace_expansions(word, options).map_or(true, |pieces| {
        pieces.is_some_and(|pieces| {
            pieces
                .iter()
                .any(|piece| matches!(piece, BraceExpressionOrText::Expr(_)))
        })
    });
    if !has_expression || word::parse(word, options).is_ok_and(|pieces| copies_whole(&pieces)) {
        return Ok(());
    }
    Err(ShellInspectionError::new(format!(
        "brace expansion in `{word}` can reassemble shell syntax from its parts; assign the \
         `${{…}}` or `$(…)` value to a variable first and brace-expand that, as in `\"$v\".{{a,b}}`"
    )))
}

/// Whether brace expansion copies each of these pieces whole into every
/// result, so the reparse reads it back unchanged.
fn copies_whole(pieces: &[WordPieceWithSource]) -> bool {
    pieces.iter().all(|piece| match &piece.piece {
        WordPiece::Text(text) => !text.contains('$'),
        WordPiece::SingleQuotedText(_)
        | WordPiece::AnsiCQuotedText(_)
        | WordPiece::EscapeSequence(_)
        | WordPiece::TildeExpansion(_)
        | WordPiece::ParameterExpansion(ParameterExpr::Parameter {
            parameter: Parameter::Named(_) | Parameter::Positional(_) | Parameter::Special(_),
            indirect: false,
        }) => true,
        WordPiece::DoubleQuotedSequence(nested)
        | WordPiece::GettextDoubleQuotedSequence(nested) => copies_whole(nested),
        WordPiece::ParameterExpansion(_)
        | WordPiece::CommandSubstitution(_)
        | WordPiece::BackquotedCommandSubstitution(_)
        | WordPiece::ArithmeticExpression(_) => false,
    })
}

/// Parse a shell word for inspection, as Brush renders it or as written.
fn parse_word(
    text: &str,
    options: &ParserOptions,
) -> Result<Vec<WordPieceWithSource>, ShellInspectionError> {
    ensure_text_nesting_is_bounded(text, Reading::Word)?;
    word::parse(text, options).map_err(|error| {
        ShellInspectionError::new(format!("cannot inspect shell word `{text}`: {error}"))
    })
}

fn inspect_word_pieces(
    raw_word: &str,
    pieces: &[WordPieceWithSource],
    quoted: bool,
    braces: bool,
    depth: usize,
    constructs: &mut Vec<InspectedConstruct>,
    warnings: &mut Vec<String>,
) -> Result<(), ShellInspectionError> {
    for piece_with_source in pieces {
        let source = raw_word
            .get(piece_with_source.start_index..piece_with_source.end_index)
            .ok_or_else(|| {
                ShellInspectionError::new(
                    "word parser returned a construct span that is not a UTF-8 boundary",
                )
            })?;
        match &piece_with_source.piece {
            WordPiece::DoubleQuotedSequence(nested)
            | WordPiece::GettextDoubleQuotedSequence(nested) => {
                inspect_word_pieces(raw_word, nested, true, braces, depth, constructs, warnings)?;
            }
            WordPiece::CommandSubstitution(body) => {
                let inspection = inspect_shell_at_depth(body, depth + 1)?;
                constructs.push(InspectedConstruct {
                    kind: ShellConstructKind::CommandSubstitution,
                    source: source.to_string(),
                    body: body.clone(),
                    quoted,
                    inspection: Some(Box::new(inspection)),
                });
                warnings.push(substitution_value_warning(source, quoted));
            }
            WordPiece::BackquotedCommandSubstitution(body) => {
                let inspection = inspect_shell_at_depth(body, depth + 1)?;
                constructs.push(InspectedConstruct {
                    kind: ShellConstructKind::BackquoteSubstitution,
                    source: source.to_string(),
                    body: body.clone(),
                    quoted,
                    inspection: Some(Box::new(inspection)),
                });
                warnings.push(substitution_value_warning(source, quoted));
            }
            WordPiece::ArithmeticExpression(expression) => {
                if contains_nested_command_syntax(&expression.value) {
                    return Err(ShellInspectionError::new(
                        "command syntax nested inside arithmetic expansion cannot be represented safely",
                    ));
                }
                ensure_static_arithmetic_expression(&expression.value, "arithmetic expansion")?;
                constructs.push(InspectedConstruct {
                    kind: ShellConstructKind::ArithmeticExpansion,
                    source: source.to_string(),
                    body: expression.value.clone(),
                    quoted,
                    inspection: None,
                });
            }
            WordPiece::ParameterExpansion(expression) => {
                if contains_nested_command_syntax(source) {
                    return Err(ShellInspectionError::new(
                        "command syntax nested inside parameter expansion cannot be represented safely",
                    ));
                }
                ensure_parameter_expansion_is_non_executing(expression, braces, depth)?;
            }
            WordPiece::Text(text)
                if text.ends_with('$')
                    && raw_word
                        .get(piece_with_source.end_index..)
                        .and_then(|rest| rest.strip_prefix('{'))
                        .and_then(|rest| rest.split_once('}'))
                        .is_some_and(|(parameter, _)| parameter.contains("<<")) =>
            {
                return Err(ShellInspectionError::new(
                    "cannot inspect a here-document operator in unparsed parameter text",
                ));
            }
            // Brush's word parser reads `$(` as text when its tokenizer cannot
            // find the substitution's end, as when a here-document's state
            // crosses a later construct inside it. POSIX shells run it.
            WordPiece::Text(text)
                if text.ends_with('$')
                    && (raw_word.get(piece_with_source.end_index..))
                        .is_some_and(|rest| rest.starts_with('(')) =>
            {
                return Err(ShellInspectionError::new(
                    "Brush reads a `$(` as text, where POSIX shells start a command substitution",
                ));
            }
            WordPiece::Text(_)
            | WordPiece::SingleQuotedText(_)
            | WordPiece::AnsiCQuotedText(_)
            | WordPiece::TildeExpansion(_)
            | WordPiece::EscapeSequence(_) => {}
        }
    }
    Ok(())
}

fn ensure_static_arithmetic_expression(
    expression: &str,
    context: &str,
) -> Result<(), ShellInspectionError> {
    // brush-parser's arithmetic grammar recurses once per operator or group,
    // and nothing else bounds it: the operators are not nesting drivers.
    if expression.bytes().filter(u8::is_ascii_punctuation).count() > MAX_NESTING_DRIVERS {
        return Err(ShellInspectionError::new(format!(
            "{context} holds more than {MAX_NESTING_DRIVERS} operators, too many to parse safely"
        )));
    }
    let parsed = brush_parser::arithmetic::parse(expression).map_err(|_| {
        ShellInspectionError::new(format!(
            "{context} is not statically evaluable; only integer literals and operators without \
             shell expansions may be approved"
        ))
    })?;
    if is_state_free_arithmetic_expression(&parsed) {
        Ok(())
    } else {
        Err(ShellInspectionError::new(format!(
            "{context} depends on runtime shell state; variables, array references, and \
             assignments cannot be approved from source alone"
        )))
    }
}

fn is_state_free_arithmetic_expression(expression: &ArithmeticExpr) -> bool {
    match expression {
        ArithmeticExpr::Literal(_) => true,
        ArithmeticExpr::UnaryOp(_, operand) => is_state_free_arithmetic_expression(operand),
        ArithmeticExpr::BinaryOp(_, left, right) => {
            is_state_free_arithmetic_expression(left) && is_state_free_arithmetic_expression(right)
        }
        ArithmeticExpr::Conditional(condition, then_expression, else_expression) => {
            is_state_free_arithmetic_expression(condition)
                && is_state_free_arithmetic_expression(then_expression)
                && is_state_free_arithmetic_expression(else_expression)
        }
        ArithmeticExpr::Reference(_)
        | ArithmeticExpr::Assignment(_, _)
        | ArithmeticExpr::BinaryAssignment(_, _, _)
        | ArithmeticExpr::UnaryAssignment(_, _) => false,
    }
}

fn ensure_parameter_expansion_is_non_executing(
    expression: &ParameterExpr,
    braces: bool,
    depth: usize,
) -> Result<(), ShellInspectionError> {
    if let ParameterExpr::Transform {
        op: ParameterTransformOp::PromptExpand,
        ..
    } = expression
    {
        return Err(ShellInspectionError::new(
            "prompt-expanding parameter transformation `@P` can execute shell syntax obtained \
             from runtime state",
        ));
    }

    if let ParameterExpr::Substring { offset, length, .. } = expression {
        ensure_static_arithmetic_expression(&offset.value, "parameter substring offset")?;
        if let Some(length) = length {
            ensure_static_arithmetic_expression(&length.value, "parameter substring length")?;
        }
    }

    for operand in parameter_operands(expression) {
        ensure_parameter_operand_is_non_executing(operand, braces, depth + 1)?;
    }

    let Some((parameter, indirect)) = parameter_reference(expression) else {
        return Ok(());
    };
    if indirect {
        return Err(ShellInspectionError::new(
            "indirect parameter expansion can reinterpret runtime state as an array reference \
             and cannot be approved from source alone",
        ));
    }
    if let Parameter::NamedWithIndex { index, .. } = parameter {
        ensure_static_arithmetic_expression(index, "parameter array subscript")?;
    }
    Ok(())
}

/// Brush expands a parameter's operand words (a default, an alternative, an
/// error message, a pattern, a replacement) when it uses them, so a parameter
/// expansion nested in one gets the same checks as one at the top level.
/// Operands are read the way a here-document body is, with quotes as text:
/// inside double quotes bash keeps an operand's single quotes literal, and
/// this reading finds every expansion a quote-aware reading would.
fn ensure_parameter_operand_is_non_executing(
    operand: &str,
    braces: bool,
    depth: usize,
) -> Result<(), ShellInspectionError> {
    if depth > MAX_INSPECTION_DEPTH {
        return Err(ShellInspectionError::new(format!(
            "parameter expansion exceeded the maximum nesting depth of {MAX_INSPECTION_DEPTH}"
        )));
    }
    ensure_text_nesting_is_bounded(operand, Reading::HereDocument)?;
    let options = ParserOptions::default();
    let pieces = word::parse_heredoc(operand, &options).map_err(|error| {
        ShellInspectionError::new(format!(
            "cannot inspect parameter operand `{operand}`: {error}"
        ))
    })?;
    ensure_operand_pieces_are_non_executing(&pieces, braces, depth)?;
    if !braces {
        return Ok(());
    }
    // Where Brush brace-expands the word, it brace-expands an operand too.
    // The raw operand ends at its first unquoted `}`, so it never holds a
    // whole brace expression, but inside double quotes Brush first strips
    // the operand's own outer quotes or, failing those, adds its own.
    let quoted = operand
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .map_or_else(|| format!("\"{operand}\""), str::to_owned);
    ensure_brace_expansion_is_inert(&quoted, &options)
}

fn ensure_operand_pieces_are_non_executing(
    pieces: &[WordPieceWithSource],
    braces: bool,
    depth: usize,
) -> Result<(), ShellInspectionError> {
    for piece in pieces {
        match &piece.piece {
            WordPiece::DoubleQuotedSequence(nested)
            | WordPiece::GettextDoubleQuotedSequence(nested) => {
                ensure_operand_pieces_are_non_executing(nested, braces, depth)?;
            }
            WordPiece::ParameterExpansion(expression) => {
                ensure_parameter_expansion_is_non_executing(expression, braces, depth)?;
            }
            WordPiece::CommandSubstitution(_) | WordPiece::BackquotedCommandSubstitution(_) => {
                return Err(ShellInspectionError::new(
                    "command syntax nested inside parameter expansion cannot be represented safely",
                ));
            }
            // Only `$[…]` reaches here: `$((` is refused above as `$(`.
            WordPiece::ArithmeticExpression(_) => {
                return Err(ShellInspectionError::new(
                    "arithmetic nested inside parameter expansion cannot be represented safely",
                ));
            }
            WordPiece::Text(_)
            | WordPiece::SingleQuotedText(_)
            | WordPiece::AnsiCQuotedText(_)
            | WordPiece::TildeExpansion(_)
            | WordPiece::EscapeSequence(_) => {}
        }
    }
    Ok(())
}

/// The operand words Brush expands for `expression`. Every variant is
/// listed, so a new form fails to compile here until it is classified.
fn parameter_operands(expression: &ParameterExpr) -> Vec<&str> {
    match expression {
        ParameterExpr::UseDefaultValues {
            default_value: operand,
            ..
        }
        | ParameterExpr::AssignDefaultValues {
            default_value: operand,
            ..
        }
        | ParameterExpr::IndicateErrorIfNullOrUnset {
            error_message: operand,
            ..
        }
        | ParameterExpr::UseAlternativeValue {
            alternative_value: operand,
            ..
        }
        | ParameterExpr::RemoveSmallestSuffixPattern {
            pattern: operand, ..
        }
        | ParameterExpr::RemoveLargestSuffixPattern {
            pattern: operand, ..
        }
        | ParameterExpr::RemoveSmallestPrefixPattern {
            pattern: operand, ..
        }
        | ParameterExpr::RemoveLargestPrefixPattern {
            pattern: operand, ..
        }
        | ParameterExpr::UppercaseFirstChar {
            pattern: operand, ..
        }
        | ParameterExpr::UppercasePattern {
            pattern: operand, ..
        }
        | ParameterExpr::LowercaseFirstChar {
            pattern: operand, ..
        }
        | ParameterExpr::LowercasePattern {
            pattern: operand, ..
        } => operand.iter().map(String::as_str).collect(),
        ParameterExpr::ReplaceSubstring {
            pattern,
            replacement,
            ..
        } => std::iter::once(pattern.as_str())
            .chain(replacement.as_deref())
            .collect(),
        ParameterExpr::Parameter { .. }
        | ParameterExpr::ParameterLength { .. }
        | ParameterExpr::Substring { .. }
        | ParameterExpr::Transform { .. }
        | ParameterExpr::VariableNames { .. }
        | ParameterExpr::MemberKeys { .. } => Vec::new(),
    }
}

#[allow(clippy::match_same_arms)]
fn parameter_reference(expression: &ParameterExpr) -> Option<(&Parameter, bool)> {
    match expression {
        ParameterExpr::Parameter {
            parameter,
            indirect,
        }
        | ParameterExpr::UseDefaultValues {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::AssignDefaultValues {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::IndicateErrorIfNullOrUnset {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::UseAlternativeValue {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::ParameterLength {
            parameter,
            indirect,
        }
        | ParameterExpr::RemoveSmallestSuffixPattern {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::RemoveLargestSuffixPattern {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::RemoveSmallestPrefixPattern {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::RemoveLargestPrefixPattern {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::Substring {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::Transform {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::UppercaseFirstChar {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::UppercasePattern {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::LowercaseFirstChar {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::LowercasePattern {
            parameter,
            indirect,
            ..
        }
        | ParameterExpr::ReplaceSubstring {
            parameter,
            indirect,
            ..
        } => Some((parameter, *indirect)),
        ParameterExpr::VariableNames { .. } | ParameterExpr::MemberKeys { .. } => None,
    }
}

/// The here-document tags of the simple commands among `nodes`.
fn here_document_tags(nodes: &[InspectNode<'_>]) -> Vec<SourceSpan> {
    let mut tags = Vec::new();
    for node in nodes {
        if let InspectNode::Simple(simple) = node {
            let prefix = simple.prefix.iter().flat_map(|prefix| &prefix.0);
            for item in prefix.chain(simple.suffix.iter().flat_map(|suffix| &suffix.0)) {
                if let CommandPrefixOrSuffixItem::IoRedirect(IoRedirect::HereDocument(
                    _,
                    document,
                )) = item
                {
                    tags.extend(document.here_end.location());
                }
            }
        }
    }
    tags
}

/// Refuses source whose Brush tokens do not tile it: a token inside another,
/// or text outside every token that is more than blanks, a comment or a line
/// continuation. While a here-document is pending, Brush's tokenizer moves the
/// tokens inside a later `$(…)` or `${…}` on the operator's line out to the
/// outer command (`cat <<EOF; echo "$(printf hidden)"` reports `printf` as an
/// argument), and at a newline inside a `$(…)` it starts the body there (the
/// line after `cat <<EOF $(true` is body text). POSIX shells read each
/// construct whole. A tag inside another token is refused first, with the
/// delimiter's message; the parse tree keeps no span for a for-loop name or an
/// array element, so the spans come from the tokens. Each `$(…)` body is
/// checked again as written: the inspector reads Brush's rendering of it,
/// which keeps such a move but not its spans.
fn refuse_untiled_tokens(
    source: &str,
    tags: &[SourceSpan],
    options: &ParserOptions,
    depth: usize,
) -> Result<(), ShellInspectionError> {
    // The as-written recursion below gets the inspector's depth limit too.
    if depth > MAX_INSPECTION_DEPTH {
        return Err(ShellInspectionError::new(format!(
            "shell inspection exceeded the maximum nesting depth of {MAX_INSPECTION_DEPTH}"
        )));
    }
    let tokens = brush_parser::tokenize_str_with_options(source, &options.tokenizer_options())
        .map_err(|error| ShellInspectionError::new(format!("malformed shell syntax: {error}")))?;
    for tag in tags {
        // A nested expansion on the introducer line can span the start of
        // the body. Keep that combination outside the inspection contract.
        let rest = source.get(tag.end.byte_offset..).ok_or_else(|| {
            ShellInspectionError::new("here-document tag ends outside the source")
        })?;
        let header = rest.split('\n').next().unwrap_or_default();
        if contains_nested_command_syntax(header) || header.contains("${") {
            return Err(ShellInspectionError::new(
                "cannot inspect a nested expansion while a here-document is pending",
            ));
        }
        if let Some(word) = tokens
            .iter()
            .map(brush_parser::Token::location)
            .find(|word| {
                (word.start.byte_offset, word.end.byte_offset)
                    != (tag.start.byte_offset, tag.end.byte_offset)
                    && word.start.byte_offset <= tag.start.byte_offset
                    && tag.end.byte_offset <= word.end.byte_offset
            })
        {
            return Err(ShellInspectionError::new(format!(
                "here-document delimiter lies inside the word `{}`, which is not a plain word, \
                 the only delimiter the inspector accepts",
                slice_byte_range(source, word.start.byte_offset, word.end.byte_offset)?
            )));
        }
    }
    let text = |start: usize, end: usize| {
        source.get(start..end).ok_or_else(|| {
            ShellInspectionError::new("tokenizer returned a source span outside the command")
        })
    };
    let refuse_text_between = |start: usize, end: usize| {
        let mut between = text(start, end)?;
        // A line continuation's newline can start the next token's span.
        if between.ends_with('\\') {
            between = text(start, end + 1)?;
        }
        let blank = between.chars().all(|c| c == ' ' || c == '\t')
            || brush_parser::tokenize_str_with_options(between, &options.tokenizer_options())
                .is_ok_and(|tokens| tokens.is_empty());
        if blank {
            Ok(())
        } else {
            Err(ShellInspectionError::new(format!(
                "`{}` lies outside every token Brush reads; POSIX shells read it where it \
                 is written",
                between.trim_matches([' ', '\t'])
            )))
        }
    };
    let mut spans: Vec<_> = (tokens.iter().map(brush_parser::Token::location))
        .filter(|span| span.start.byte_offset < span.end.byte_offset)
        .collect();
    // A word sorts before the tokens inside it.
    spans.sort_by_key(|span| {
        (
            span.start.byte_offset,
            std::cmp::Reverse(span.end.byte_offset),
        )
    });
    let mut covered = 0;
    for (index, span) in spans.iter().enumerate() {
        if span.start.byte_offset < covered {
            let word = spans[index - 1];
            return Err(ShellInspectionError::new(format!(
                "`{}` lies inside the word `{}`, but Brush reads it as a token of its own; \
                 POSIX shells read the word whole",
                text(span.start.byte_offset, span.end.byte_offset)?.trim_start(),
                text(word.start.byte_offset, word.end.byte_offset)?.trim_start()
            )));
        }
        refuse_text_between(covered, span.start.byte_offset)?;
        covered = span.end.byte_offset;
    }
    refuse_text_between(covered, source.len())?;
    for (index, token) in tokens.iter().enumerate() {
        let brush_parser::Token::Word(_, span) = token else {
            continue;
        };
        // A here-document body is data, or inspected as written.
        if is_here_document_body(&tokens, index) {
            continue;
        }
        let written = text(span.start.byte_offset, span.end.byte_offset)?;
        if written.contains("$(") {
            refuse_untiled_substitutions(&parse_word(written, options)?, options, depth)?;
        }
    }
    Ok(())
}

/// Checks each `$(…)` body in `pieces`, as written, with `refuse_untiled_tokens`.
fn refuse_untiled_substitutions(
    pieces: &[WordPieceWithSource],
    options: &ParserOptions,
    depth: usize,
) -> Result<(), ShellInspectionError> {
    for piece_with_source in pieces {
        match &piece_with_source.piece {
            WordPiece::DoubleQuotedSequence(nested)
            | WordPiece::GettextDoubleQuotedSequence(nested) => {
                refuse_untiled_substitutions(nested, options, depth)?;
            }
            WordPiece::CommandSubstitution(body) => {
                refuse_untiled_tokens(body, &[], options, depth + 1)?;
            }
            _ => {}
        }
    }
    Ok(())
}

/// A refusal or warning as written, except that every character `escape_debug`
/// escapes, other than quotes and backslashes, is escaped: a raw carriage
/// return lets the rest of the message overwrite its start, a raw newline
/// splits it, and a bidirectional control such as U+202E reorders it. Its
/// output is text it leaves alone, so escaping twice changes nothing.
fn escape_for_message(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\'' | '"' | '\\' => escaped.push(c),
            _ => escaped.extend(c.escape_debug()),
        }
    }
    escaped
}

/// Whether a here-document tag, as written in `source`, is a plain word that
/// Brush and POSIX shells read alike: letters, digits, `_`, `.` and `-`;
/// bare, wholly in single or double quotes, or after one backslash. It must
/// follow `<<` or `<<-` (blanks allowed) and end its word, so a tag Brush
/// split from the rest of its word fails.
fn is_plain_here_document_tag(tag: &Word, source: &str) -> bool {
    let Some(span) = &tag.loc else {
        return false;
    };
    let (start, end) = (span.start.byte_offset, span.end.byte_offset);
    let (Some(before), Some(written), Some(after)) = (
        source.get(..start),
        source.get(start..end),
        source.get(end..),
    ) else {
        return false;
    };
    let operator = before.trim_end_matches([' ', '\t']);
    let quoted = |quote| written.strip_prefix(quote)?.strip_suffix(quote);
    let word = (written.strip_prefix('\\'))
        .or_else(|| quoted('\''))
        .or_else(|| quoted('"'))
        .unwrap_or(written);
    written == tag.value
        && (operator.ends_with("<<") || operator.ends_with("<<-"))
        && after
            .chars()
            .next()
            .is_none_or(|c| " \t\n;&|<>()".contains(c))
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn contains_nested_command_syntax(source: &str) -> bool {
    source.contains("$(") || source.contains('`')
}

fn substitution_value_warning(source: &str, quoted: bool) -> String {
    if quoted {
        format!(
            "substitution `{source}` has no inspectable value until its inner command source runs; inside double quotes or a here-document body the captured output is not field-split or pathname-expanded"
        )
    } else {
        format!(
            "substitution `{source}` has no inspectable value until its inner command source runs; unquoted output is subject to field splitting and pathname expansion"
        )
    }
}

pub(crate) fn static_shell_word(
    word: &Word,
    options: &ParserOptions,
) -> Result<String, ShellInspectionError> {
    // `{` nests only where brace expansion reads the word.
    let braces = may_contain_brace_expansion(&word.value);
    ensure_text_nesting_is_bounded(
        &word.value,
        if braces {
            Reading::Braces
        } else {
            Reading::Word
        },
    )?;
    if braces
        && word::parse_brace_expansions(&word.value, options)
            .map_err(|error| {
                ShellInspectionError::new(format!(
                    "cannot analyze brace expansion in `{}`: {error}",
                    word.value
                ))
            })?
            .is_some()
    {
        return Err(ShellInspectionError::new(
            "brace expansion can produce multiple runtime words",
        ));
    }
    let pieces = word::parse(&word.value, options).map_err(|error| {
        ShellInspectionError::new(format!("cannot parse `{}`: {error}", word.value))
    })?;
    let mut value = String::new();
    append_static_pieces(&pieces, false, &mut value)?;
    Ok(value)
}

/// Only unquoted text can contain a complete range. Keep the old refusal
/// for invalid steps even though the parser now returns the range as text.
/// Ask Brush to recognize the bounds with a representable step so its own
/// grammar decides which numbers and character pairs form a sequence.
fn check_brace_increment(
    pieces: &[WordPieceWithSource],
    options: &ParserOptions,
) -> Result<(), ShellInspectionError> {
    for piece in pieces {
        let WordPiece::Text(text) = &piece.piece else {
            continue;
        };
        for part in text.split_inclusive('}') {
            let Some((_, range)) = part.strip_suffix('}').and_then(|s| s.rsplit_once('{')) else {
                continue;
            };
            let Some((bounds, step)) = range.rsplit_once("..") else {
                continue;
            };
            let digits = step.strip_prefix(['-', '+']).unwrap_or(step);
            if !bounds.contains("..")
                || digits.is_empty()
                || !digits.bytes().all(|byte| byte.is_ascii_digit())
                || matches!(step.parse::<i64>(), Ok(value) if value != i64::MIN)
            {
                continue;
            }
            let probe = format!("{{{bounds}..1}}");
            let parsed = word::parse_brace_expansions(&probe, options).map_err(|error| {
                ShellInspectionError::new(format!("cannot analyze brace sequence: {error}"))
            })?;
            // A comma list has at least two members. A sequence has one.
            if matches!(parsed.as_deref(), Some([BraceExpressionOrText::Expr(members)]) if members.len() == 1)
            {
                return Err(ShellInspectionError::new("brace increment is out of range"));
            }
        }
    }
    Ok(())
}

fn may_contain_brace_expansion(word: &str) -> bool {
    word.split_once('{').is_some_and(|(_, after_open)| {
        after_open
            .rsplit_once('}')
            .is_some_and(|(inside, _)| inside.contains(',') || inside.contains(".."))
    })
}

fn append_static_pieces(
    pieces: &[WordPieceWithSource],
    quoted: bool,
    output: &mut String,
) -> Result<(), ShellInspectionError> {
    for piece_with_source in pieces {
        match &piece_with_source.piece {
            WordPiece::Text(text) => {
                if !quoted && has_pathname_expansion(text) {
                    return Err(ShellInspectionError::new(
                        "unquoted pathname expansion makes the runtime word dynamic",
                    ));
                }
                output.push_str(text);
            }
            WordPiece::SingleQuotedText(text) => output.push_str(text),
            WordPiece::DoubleQuotedSequence(nested) => {
                append_static_pieces(nested, true, output)?;
            }
            WordPiece::EscapeSequence(escaped) => {
                output.extend(escaped.chars().skip(1));
            }
            WordPiece::AnsiCQuotedText(_)
            | WordPiece::GettextDoubleQuotedSequence(_)
            | WordPiece::TildeExpansion(_)
            | WordPiece::ParameterExpansion(_)
            | WordPiece::CommandSubstitution(_)
            | WordPiece::BackquotedCommandSubstitution(_)
            | WordPiece::ArithmeticExpression(_) => {
                return Err(ShellInspectionError::new(
                    "runtime expansion determines the resulting word",
                ));
            }
        }
    }
    Ok(())
}

fn has_pathname_expansion(text: &str) -> bool {
    text.contains(['*', '?', '[', '(', ')'])
}

/// Refuse Brush's assignment-producing `printf` mode. `assign_to_named_parameter`
/// reparses the `-v` target as shell assignment syntax, including array
/// subscripts. Rejecting every `-v` target is intentionally more conservative
/// than attempting to duplicate that runtime grammar here.
///
/// A dynamic first argument also fails closed: after expansion and field
/// splitting it could select `-v` (or disappear and expose a following `-v`).
fn ensure_brush_printf_is_projectable(
    argv_words: &[&Word],
    options: &ParserOptions,
) -> Result<(), ShellInspectionError> {
    let Some(first_argument) = argv_words.get(1) else {
        return Ok(());
    };
    let first_argument = static_shell_word(first_argument, options).map_err(|_| {
        ShellInspectionError::new(
            "Brush `printf` has a dynamic first argument that could select `-v`; assignment \
             targets that are reparsed from runtime shell state cannot be approved from source",
        )
    })?;

    if first_argument != "--" && first_argument.starts_with("-v") {
        return Err(ShellInspectionError::new(
            "Brush `printf -v` reparses its assignment target against runtime shell state and is \
             deliberately excluded from the stable inspection projection",
        ));
    }

    Ok(())
}

fn is_find_program(program: &str) -> bool {
    classification_basename(program) == "find"
}

fn is_timeout_program(program: &str) -> bool {
    classification_basename(program) == "timeout"
}

/// Project one literal timeout wrapper, retaining the original command. This
/// recognizes a bounded subset of GNU coreutils timeout 9.4. Without
/// `--foreground`, the native wrapper creates its own process group; its child
/// can outlive the tool's timeout or cancellation. Projection promises neither
/// interception nor a lifetime bound.
fn inspect_timeout_descendants(
    words: &[&Word],
    source: &str,
    options: &ParserOptions,
    warnings: &mut Vec<String>,
) -> Result<Vec<DescendantExec>, ShellInspectionError> {
    let invalid = || {
        ShellInspectionError::new(
        "`timeout` requires recognized literal options, a nonnegative finite duration, and a static descendant executable",
    )
    };
    let literal = |index: usize| {
        words
            .get(index)
            .ok_or_else(invalid)
            .and_then(|word| static_shell_word(word, options).map_err(|_| invalid()))
    };
    let duration = |value: &str| {
        let number = value.strip_suffix(['s', 'm', 'h', 'd']).unwrap_or(value);
        number
            .parse::<f64>()
            .is_ok_and(|n| n.is_finite() && n >= 0.0)
    };
    let signal =
        |value: &str| !value.is_empty() && value.bytes().all(|c| c.is_ascii_alphanumeric());
    let mut foreground = false;
    let mut index = 1;
    loop {
        let option = literal(index)?;
        match option.as_str() {
            "--" => {
                index += 1;
                break;
            }
            "--foreground" => {
                foreground = true;
                index += 1;
            }
            "--preserve-status" | "--verbose" | "-v" => {
                index += 1;
            }
            "-s" | "--signal" | "-k" | "--kill-after" => {
                let value = literal(index + 1)?;
                let valid = if matches!(option.as_str(), "-s" | "--signal") {
                    signal(&value)
                } else {
                    duration(&value)
                };
                if !valid {
                    return Err(invalid());
                }
                index += 2;
            }
            _ if option.starts_with("--signal=") => {
                if !signal(&option["--signal=".len()..]) {
                    return Err(invalid());
                }
                index += 1;
            }
            _ if option.starts_with("--kill-after=") => {
                if !duration(&option["--kill-after=".len()..]) {
                    return Err(invalid());
                }
                index += 1;
            }
            _ if option.starts_with('-') => return Err(invalid()),
            _ => break,
        }
    }
    if !duration(&literal(index)?) {
        return Err(invalid());
    }
    let child_index = index + 1;
    let program = literal(child_index)?;
    // GNU stops option parsing at the duration. Refuse option-like command
    // names as other implementations may instead treat them as more options.
    if program.is_empty() || program.starts_with('-') {
        return Err(invalid());
    }
    // Do not hide a second dispatcher below the one represented here. Find's
    // existing explicit child inventory is folded below; other wrappers fail.
    if let Some(reason) = unprojectable_program_reason(&program) {
        return Err(ShellInspectionError::new(format!(
            "`timeout` descendant `{program}` cannot be projected statically: {reason}"
        )));
    }
    let mut reason = format!(
        "external `timeout` spawns `{program}` itself; Brush cannot independently intercept that descendant process"
    );
    if !foreground {
        reason.push_str(
            "; without `--foreground`, GNU `timeout` puts the wrapped command in its own process group, so it can outlive the tool's timeout or cancellation",
        );
    }
    warnings.push(reason.clone());
    let mut children = vec![DescendantExec {
        program: program.clone(),
        argv: words[child_index..]
            .iter()
            .map(|word| word.value.clone())
            .collect(),
        source: source_between_words(words[0], words[words.len() - 1], source)
            .ok_or_else(invalid)?,
        reason,
    }];
    if is_find_program(&program) {
        children.extend(inspect_find_descendants(
            &words[child_index..],
            source,
            options,
            warnings,
        )?);
    }
    Ok(children)
}

fn unprojectable_program_reason(program: &str) -> Option<&'static str> {
    let basename = classification_basename(program);

    if matches!(
        basename.as_str(),
        "eval"
            | "source"
            | "."
            | "trap"
            | "fc"
            | "builtin"
            | "command"
            | "env"
            | "xargs"
            | "exec"
            | "parallel"
            | "sudo"
            | "doas"
            | "nice"
            | "nohup"
            | "setsid"
            | "time"
            | "timeout"
            | "stdbuf"
            | "chroot"
            | "su"
            | "runuser"
            | "busybox"
            | "watch"
            // Brush runs an alias's body in place of its name, and an empty
            // body turns any suffix `name[i]=v` into an assignment.
            | "alias"
    ) {
        return Some(
            "this dispatcher can select, construct, or evaluate another command that is absent \
             from the flattened inventory",
        );
    }

    if is_shell_or_interpreter(&basename) {
        return Some(
            "this shell or interpreter can load or evaluate runtime code whose commands are \
             absent from the flattened inventory",
        );
    }

    None
}

/// Produce a classification-only basename for Windows and Unix spellings.
///
/// Windows executable lookup is case-insensitive and recognizes the standard
/// PATHEXT executable suffixes. This normalized copy is never written into the
/// public projection; `program`, `argv`, and exact source retain their original
/// spelling.
fn classification_basename(program: &str) -> String {
    let basename = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let lowercase = basename.to_ascii_lowercase();
    for suffix in [".exe", ".com", ".bat", ".cmd"] {
        if let Some(stem) = lowercase.strip_suffix(suffix) {
            if !stem.is_empty() {
                return stem.to_string();
            }
        }
    }
    lowercase
}

pub(crate) fn ordinary_exec_program(program: &str) -> bool {
    unprojectable_program_reason(program).is_none()
        || is_shell_or_interpreter(&classification_basename(program))
}

fn is_shell_or_interpreter(basename: &str) -> bool {
    matches!(
        basename,
        "sh" | "ash"
            | "bash"
            | "dash"
            | "zsh"
            | "ksh"
            | "ksh93"
            | "mksh"
            | "fish"
            | "csh"
            | "tcsh"
            | "nu"
            | "elvish"
            | "xonsh"
            | "pwsh"
            | "powershell"
            | "cmd"
            | "python"
            | "python2"
            | "python3"
            | "pypy"
            | "pypy3"
            | "perl"
            | "ruby"
            | "php"
            | "lua"
            | "luajit"
            | "node"
            | "nodejs"
            | "deno"
            | "bun"
            | "tclsh"
            | "wish"
            | "awk"
            | "gawk"
            | "mawk"
            | "nawk"
            | "r"
            | "rscript"
            | "julia"
            | "osascript"
    ) || ["python", "pypy", "perl", "ruby", "php", "lua", "node"]
        .iter()
        .any(|stem| has_numeric_version_suffix(basename, stem))
}

fn has_numeric_version_suffix(basename: &str, stem: &str) -> bool {
    basename.strip_prefix(stem).is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.chars().any(|character| character.is_ascii_digit())
            && suffix
                .chars()
                .all(|character| character.is_ascii_digit() || matches!(character, '.' | '-'))
    })
}

fn inspect_find_descendants(
    argv_words: &[&Word],
    containing_source: &str,
    options: &ParserOptions,
    warnings: &mut Vec<String>,
) -> Result<Vec<DescendantExec>, ShellInspectionError> {
    let argv = argv_words
        .iter()
        .map(|word| {
            static_shell_word(word, options).map_err(|reason| {
                ShellInspectionError::new(format!(
                    "dynamic `find` argument `{}` prevents proving whether it delegates child execution: {reason}",
                    word.value
                ))
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut descendants = Vec::new();
    let mut index = 1_usize;

    while index < argv.len() {
        let action = argv[index].as_str();
        if !matches!(action, "-exec" | "-execdir" | "-ok" | "-okdir") {
            index += 1;
            continue;
        }
        let program_index = index + 1;
        if program_index >= argv.len() {
            return Err(ShellInspectionError::new(format!(
                "`find {action}` is missing its descendant executable"
            )));
        }
        let terminator_index = (program_index + 1..argv.len())
            .find(|candidate| {
                argv[*candidate] == ";"
                    || (argv[*candidate] == "+"
                        && *candidate > program_index
                        && argv[*candidate - 1] == "{}")
            })
            .ok_or_else(|| {
                ShellInspectionError::new(format!(
                    "`find {action}` is missing its `;` or `+` terminator"
                ))
            })?;
        let descendant_argv = argv[program_index..terminator_index].to_vec();
        let program = descendant_argv.first().cloned().ok_or_else(|| {
            ShellInspectionError::new(format!(
                "`find {action}` is missing its descendant executable"
            ))
        })?;
        if program.is_empty() {
            return Err(ShellInspectionError::new(format!(
                "`find {action}` has an empty descendant executable"
            )));
        }
        if is_timeout_program(&program) {
            return Err(ShellInspectionError::new(
                "`find` delegating to `timeout` requires a nested native dispatcher projection; only a direct timeout wrapper is represented",
            ));
        }
        let source = source_between_words(
            argv_words[index],
            argv_words[terminator_index],
            containing_source,
        )
        .unwrap_or_else(|| {
            argv_words[index..=terminator_index]
                .iter()
                .map(|word| word.value.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        });
        let reason = format!(
            "external `find` interprets `{action}` and spawns `{program}` itself; Brush cannot independently intercept that descendant process"
        );
        warnings.push(format!("find {action}: {reason}"));
        descendants.push(DescendantExec {
            program,
            argv: descendant_argv,
            source,
            reason,
        });
        index = terminator_index + 1;
    }

    Ok(descendants)
}

fn source_between_words(first: &Word, last: &Word, source: &str) -> Option<String> {
    let first = first.location()?;
    let last = last.location()?;
    slice_byte_range(source, first.start.byte_offset, last.end.byte_offset)
        .ok()
        .map(str::to_string)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod brace_tests;

// Model: gpt-6.3-astra | Harness: Codex CLI | Operator: Shawn Hartsock | Time: 10:35 EST | Date: 2026-12-27
