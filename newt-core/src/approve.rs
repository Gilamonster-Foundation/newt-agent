//! **`/herdr approve` engine: read an agent's approval prompt, classify the action,
//! and decide against an operator-set grant. No model is in this loop.**
//!
//! The text being judged (a command, a path, a page) is untrusted and can say
//! "this is safe, approve it", so the decision is a pure function of the
//! prompt's visible structure and a fixed table. Anything the table does not
//! recognise is [`Class::Unknown`], and unknown is always held for a human.
//! Epic #3548.

use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

/// What an action does. Ordered by risk, lowest first, so the worst piece of a
/// compound command is its `max`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    LocalRead,
    WebRead,
    LocalWrite,
    Unknown,
    RemoteWrite,
    /// The floor: held even under "approve everything" unless lifted on purpose.
    Destructive,
    Credentials,
    Privilege,
}

impl Class {
    pub const ALL: [Self; 8] = [
        Self::LocalRead,
        Self::WebRead,
        Self::LocalWrite,
        Self::Unknown,
        Self::RemoteWrite,
        Self::Destructive,
        Self::Credentials,
        Self::Privilege,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::LocalRead => "local-read",
            Self::WebRead => "web-read",
            Self::LocalWrite => "local-write",
            Self::Unknown => "unknown",
            Self::RemoteWrite => "remote-write",
            Self::Destructive => "destructive",
            Self::Credentials => "credentials",
            Self::Privilege => "privilege",
        }
    }

    pub fn parse(word: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == word)
    }

    pub fn floor(self) -> bool {
        self >= Self::Destructive
    }
}

/// What the operator has allowed. `Unknown` can never be granted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grant {
    allow: BTreeSet<Class>,
    lift_floor: bool,
}

impl Grant {
    pub fn new(classes: impl IntoIterator<Item = Class>, lift_floor: bool) -> Self {
        let allow = classes
            .into_iter()
            .filter(|c| *c != Class::Unknown)
            .collect();
        Self { allow, lift_floor }
    }

    pub fn classes(&self) -> impl Iterator<Item = Class> + '_ {
        self.allow.iter().copied()
    }

    pub fn lifts_floor(&self) -> bool {
        self.lift_floor
    }

    /// True when `other` allows nothing this grant does not: tightening needs
    /// no confirmation, loosening does.
    pub fn covers(&self, other: &Self) -> bool {
        other.allow.is_subset(&self.allow) && (self.lift_floor || !other.lift_floor)
    }

    pub fn describe(&self) -> String {
        let list = self
            .classes()
            .map(Class::name)
            .collect::<Vec<_>>()
            .join(", ");
        let list = if list.is_empty() {
            "nothing".into()
        } else {
            list
        };
        let floor = if self.lift_floor {
            "the safety floor is LIFTED"
        } else {
            "destructive, credential and privilege actions always wait for you"
        };
        format!("approve {list}; {floor}; anything unrecognised waits for you")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Menu,
    YesNo,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompt {
    pub kind: Kind,
    pub question: String,
    pub command: Option<String>,
    pub fetch_url: Option<String>,
    pub edit_path: Option<String>,
    /// Keys that give a one-shot yes, or `None` with the reason in `why_no_keys`.
    pub keys: Option<Vec<&'static str>>,
    pub why_no_keys: String,
}

impl Prompt {
    /// One line for the ledger. Never longer than the screen row it came from.
    pub fn summary(&self) -> String {
        let text = self
            .command
            .as_deref()
            .or(self.fetch_url.as_deref())
            .or(self.edit_path.as_deref())
            .unwrap_or(&self.question);
        text.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(160)
            .collect()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub approve: bool,
    pub class: Class,
    pub reason: String,
}

const BOX: &[char] = &['│', '┃', '║', '|', '╭', '╮', '╰', '╯'];

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).expect("static regex"));
    };
}
re!(RULE, r"^[\s─━═\-_╭╮╰╯]{10,}$");
re!(DASH, r"^[\s╌┄┈]{10,}$");
re!(
    MENU,
    r"^(?P<cur>[❯›>▶►➜→●▸])?\s*(?P<num>\d{1,2})[.)]\s+(?P<label>\S.*)$"
);
re!(ONE_SHOT_YES, r"(?i)^yes\b(?:[^,]*$)");
re!(
    PERSISTENT,
    r"(?i)don['’]?t ask|ask again|always|\ball\b|session|remember|auto|for this|until|every|switch"
);
re!(
    YES_NO,
    r"(?i)^(?P<q>.*?)\s*(?P<tok>\[Y/n\]|\(Y/n\)|\[y/N\]|\(y/N\)|\[y/n\]|\(y/n\)|\[Y/N\])\s*[:?]?\s*$"
);
re!(URL_LINE, r"^url:\s*(?P<url>\S+)$");

/// What a recognised dialog hands over: the command it frames, the URL it
/// frames, or the path named in its question.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Command,
    Fetch,
    Edit,
}

/// The closed list of approval dialogs: (shape, header over the dashed frame,
/// the one question it may ask). Anything else is unrecognised and waits.
const DIALOGS: &[(Shape, &str, &str)] = &[
    (
        Shape::Command,
        r"(?i)^(bash|shell)( command)?(\s+·.*)?$",
        r"(?i)^Do you want to proceed\?$",
    ),
    (
        Shape::Fetch,
        r"^(Fetch|WebFetch)\b",
        r"(?i)^Do you want to allow Claude to fetch this content\?$",
    ),
    (
        Shape::Edit,
        "",
        r"(?i)^Do you want to (?:make this edit to|create|overwrite|write to)\s+(?P<path>\S+?)\?$",
    ),
];

static DIALOG_RES: LazyLock<Vec<(Shape, Regex, Regex)>> = LazyLock::new(|| {
    DIALOGS
        .iter()
        .map(|(s, h, q)| {
            (
                *s,
                Regex::new(h).expect("header"),
                Regex::new(q).expect("question"),
            )
        })
        .collect()
});

fn clean(line: &str) -> &str {
    line.trim().trim_matches(BOX).trim()
}

fn question_above(text: &[&str], idx: usize) -> (String, usize) {
    let mut seen = 0;
    for j in (0..idx).rev() {
        if text[j].is_empty() {
            continue;
        }
        if text[j].contains('?') {
            return (text[j].to_owned(), j);
        }
        seen += 1;
        if seen >= 4 {
            break;
        }
    }
    (String::new(), idx)
}

/// The body of the dashed frame that sits just above the question at `qidx`.
/// The frame must be whole and alone since the last full-width rule: exactly
/// one dashed pair, at most three lines between it and the question, and the
/// dialog's header among the three lines above it. Otherwise `None`.
fn frame<'a>(text: &[&'a str], qidx: usize, header: &Regex) -> Option<Vec<&'a str>> {
    let start = (0..qidx)
        .rev()
        .find(|&j| RULE.is_match(text[j]))
        .map_or(0, |j| j + 1);
    let dashes: Vec<usize> = (start..qidx).filter(|&j| DASH.is_match(text[j])).collect();
    let [d1, d2] = dashes[..] else { return None };
    let gap = text[d2 + 1..qidx].iter().filter(|l| !l.is_empty()).count();
    let above = text[start..d1]
        .iter()
        .rev()
        .filter(|l| !l.is_empty())
        .take(3);
    if gap > 3 || above.filter(|l| header.is_match(l)).count() != 1 {
        return None;
    }
    let body: Vec<_> = text[d1 + 1..d2]
        .iter()
        .filter(|l| !l.is_empty())
        .copied()
        .collect();
    (!body.is_empty()).then_some(body)
}

/// Read what a menu dialog is asking about, from its recognised shape only.
fn finish(mut p: Prompt, text: &[&str], qidx: usize) -> Prompt {
    let Some((shape, header, m)) = DIALOG_RES
        .iter()
        .find_map(|(s, h, q)| q.captures(&p.question).map(|m| (*s, h, m)))
    else {
        return p;
    };
    if shape == Shape::Edit {
        p.edit_path = Some(m["path"].to_owned());
        return p;
    }
    let Some(body) = frame(text, qidx, header) else {
        return p;
    };
    if shape == Shape::Command {
        p.command = Some(body.join("\n"));
    } else {
        let mut urls = body.iter().filter_map(|l| URL_LINE.captures(l));
        p.fetch_url = urls
            .next()
            .filter(|_| urls.next().is_none())
            .map(|m| m["url"].to_owned());
    }
    p
}

/// Find an approval prompt that is live at the bottom of a plain-text screen.
/// A numbered menu must end within four non-blank lines of the bottom; a
/// `[Y/n]` prompt must be on the last non-blank line.
pub fn detect(screen: &str) -> Option<Prompt> {
    let raw: Vec<&str> = screen.lines().collect();
    let text: Vec<&str> = raw.iter().map(|l| clean(l)).collect();
    let nonblank: Vec<usize> = (0..text.len()).filter(|&i| !text[i].is_empty()).collect();
    let last_row = *nonblank.last()?;
    let bottom = &nonblank[nonblank.len().saturating_sub(4)..];

    if let Some(&last) = bottom.iter().rev().find(|&&i| MENU.is_match(text[i])) {
        let mut opts = Vec::new();
        let mut j = last as isize;
        while j >= 0 {
            let line = text[j as usize];
            if !line.is_empty() {
                match MENU.captures(line) {
                    Some(m) => opts.push((j as usize, m)),
                    // A long option wraps onto lines indented past the option
                    // column; they belong to the option above them.
                    None if raw[j as usize].starts_with("     ") => {}
                    None => break,
                }
            }
            j -= 1;
        }
        opts.reverse();
        let nums: Vec<usize> = opts
            .iter()
            .filter_map(|(_, m)| m["num"].parse().ok())
            .collect();
        if opts.len() >= 2 && nums == (1..=nums.len()).collect::<Vec<_>>() {
            let first = opts[0].0;
            let (question, qidx) = question_above(&text, first);
            let labels: Vec<&str> = opts
                .iter()
                .map(|(_, m)| m.name("label").map_or("", |l| l.as_str().trim()))
                .collect();
            let selected = opts.iter().position(|(_, m)| m.name("cur").is_some());
            let yes = labels
                .iter()
                .position(|l| ONE_SHOT_YES.is_match(l) && !PERSISTENT.is_match(l));
            let (keys, why) = match (yes, selected) {
                (None, _) => (None, "no one-shot Yes option"),
                (Some(_), None) => (None, "cannot tell which option is highlighted"),
                (Some(y), Some(s)) if y != s => {
                    (None, "the highlighted option is not the one-shot Yes")
                }
                _ => (Some(vec!["enter"]), ""),
            };
            let p = Prompt {
                kind: Kind::Menu,
                question,
                command: None,
                fetch_url: None,
                edit_path: None,
                keys,
                why_no_keys: why.into(),
            };
            return Some(finish(p, &text, qidx));
        }
    }

    let line = text[last_row];
    let m = YES_NO.captures(line)?;
    let mut q = m["q"].trim().to_owned();
    if q.is_empty() {
        q = question_above(&text, last_row).0;
    }
    let tok = m["tok"].to_ascii_lowercase();
    let keys = if tok.contains("y/n") && m["tok"].contains('Y') && !m["tok"].contains('N') {
        vec!["enter"]
    } else {
        vec!["y", "enter"]
    };
    let p = Prompt {
        kind: Kind::YesNo,
        question: format!("{q} {}", &m["tok"]).trim().into(),
        command: None,
        fetch_url: None,
        edit_path: None,
        keys: Some(keys),
        why_no_keys: String::new(),
    };
    Some(p)
}

/// Split a shell command into simple commands, or say why it cannot be judged.
pub fn split_command(cmd: &str) -> Result<Vec<Vec<String>>, &'static str> {
    if cmd.contains(['`', '\n'])
        || cmd.contains("$(")
        || cmd.contains("<(")
        || cmd.contains(">(")
        || cmd.contains("<<")
    {
        return Err("command substitution, heredoc or multi-line command");
    }
    let (mut pieces, mut cur, mut word, mut quote) = (
        Vec::new(),
        Vec::<String>::new(),
        String::new(),
        None::<char>,
    );
    let mut in_word = false;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;
    let flush = |cur: &mut Vec<String>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            cur.push(std::mem::take(word));
            *in_word = false;
        }
    };
    while i < chars.len() {
        let c = chars[i];
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            // Expansion and escapes are not modelled: judge nothing we cannot parse.
            (Some('"'), '$' | '\\') | (None, '$' | '\\' | '{') => {
                return Err("a variable expansion or backslash escape")
            }
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => (quote, in_word) = (Some(c), true),
            (None, c) if c.is_whitespace() => flush(&mut cur, &mut word, &mut in_word),
            (None, ';' | '&' | '|' | '<' | '>') => {
                flush(&mut cur, &mut word, &mut in_word);
                let mut op = String::from(c);
                while i + 1 < chars.len() && matches!(chars[i + 1], ';' | '&' | '|' | '<' | '>') {
                    i += 1;
                    op.push(chars[i]);
                }
                if matches!(op.as_str(), ";" | "&&" | "||" | "|") {
                    if cur.is_empty() {
                        return Err("empty command before an operator");
                    }
                    pieces.push(std::mem::take(&mut cur));
                } else {
                    // Only `>/dev/null`, `2>&1` and `2>/dev/null` are tolerated.
                    let rest: String = chars[i + 1..].iter().collect();
                    let rest = rest.trim_start();
                    if matches!(op.as_str(), ">" | ">>" | "&>") && rest.starts_with("/dev/null") {
                        i = chars.len() - rest.len() + "/dev/null".len() - 1;
                        if cur.last().is_some_and(|w| w == "1" || w == "2") {
                            cur.pop();
                        }
                    } else if op == ">&" && rest.starts_with(['1', '2']) {
                        i = chars.len() - rest.len();
                        if cur.last().is_some_and(|w| w == "1" || w == "2") {
                            cur.pop();
                        }
                    } else {
                        return Err("a redirect or background operator");
                    }
                }
            }
            (None, c) => (word.push(c), in_word = true).1,
        }
        i += 1;
    }
    if quote.is_some() {
        return Err("unbalanced quoting");
    }
    flush(&mut cur, &mut word, &mut in_word);
    if cur.is_empty() {
        return Err("trailing operator");
    }
    pieces.push(cur);
    Ok(pieces)
}

re!(
    CREDENTIALS,
    r"(?i)\.env\b|(?:^|[^a-z0-9])(?:secrets?|tokens?)(?:[^a-z0-9]|$)|passw(or)?d|credential|\.ssh/|id_(rsa|ed25519|ecdsa)|\.aws/|\.netrc|keychain|\bgpg\b|api[_-]?key|private[ _-]key|\.pem\b|\.key\b|\.p12|\.pfx|\.git-credentials|/proc/[^\s]*/environ|\.kube/|\.npmrc|/etc/shadow|\.git/config"
);
re!(
    PRIVILEGE,
    r"^(sudo|doas|su|chmod|chown|chgrp|setcap|visudo|csrutil|systemctl|launchctl)$"
);
re!(
    DESTRUCTIVE_CMD,
    r"^(rm|rmdir|shred|mkfs|dd|truncate|unlink|kill|killall|pkill)$"
);
re!(
    READ_CMD,
    r"^(ls|pwd|wc|head|tail|cat|rg|grep|which|file|stat|du|tree|date|echo|true|false|test|basename|dirname|realpath|uname|whoami|id|hostname|ps|df|diff|sort|uniq|cut|jq)$"
);
re!(
    LOCAL_WRITE_CMD,
    r"^(mkdir|touch|cp|mv|tee|rustfmt|prettier|eslint|shfmt|shellcheck|black|isort|ruff|pytest|mypy|pyright|gofmt)$"
);

fn flag(words: &[String], pred: impl Fn(&str) -> bool) -> bool {
    words.iter().any(|w| pred(w))
}

/// A short-flag cluster (`-sXPOST`, `-oFILE`) that contains any of `letters`.
fn short(a: &str, letters: &str) -> bool {
    a.starts_with('-') && !a.starts_with("--") && a[1..].chars().any(|c| letters.contains(c))
}

/// A path that leaves the project: absolute, `~` or containing `..`.
fn outside(path: &str) -> bool {
    path.starts_with(['/', '~']) || path.split('/').any(|s| s == "..")
}

/// A write target the agent must not touch unasked: outside the project, or any
/// dot-file or dot-directory (its own permissions, hooks, CI, `.git/`).
fn protected(path: &str) -> bool {
    outside(path)
        || path.contains(['{', '\\'])
        || path.as_bytes().get(1) == Some(&b':')
        || path
            .split('/')
            .any(|s| s.starts_with('.') && !matches!(s, "." | "..."))
}

/// The one path rule every command goes through. Every argument is read as a
/// bare word, as the value after `=`, and as anything attached to a short
/// option; none may name a path outside the project, and for a write class
/// (`strict`) none may name a dot-file or dot-directory either.
fn args_ok(w: &[String], strict: bool) -> bool {
    let bad = |c: &str| if strict { protected(c) } else { outside(c) };
    w[1..].iter().all(|a| {
        let mut cands = vec![];
        if let Some((_, v)) = a.split_once('=') {
            cands.push(v);
        }
        if a.starts_with("--") {
        } else if a.starts_with('-') {
            cands.extend(
                (1..a.len())
                    .filter(|&i| a.is_char_boundary(i))
                    .map(|i| &a[i..]),
            );
        } else {
            cands.push(a);
        }
        // `-d @file` reads the file: judge the name behind the `@` too.
        !cands
            .into_iter()
            .any(|c| bad(c) || bad(c.trim_start_matches('@')))
    })
}

/// A `git push` that names no URL, refspec or hook: optional `-u`, an optional
/// remote that is a plain name, optional plain branch names.
fn closed_push(w: &[String]) -> bool {
    let plain = |a: &str| {
        a.starts_with(|c: char| c.is_ascii_alphanumeric())
            && a.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c))
            && !a.contains("//")
    };
    let mut names = 0;
    w[2..].iter().all(|a| {
        if a.starts_with('-') {
            return matches!(a.as_str(), "-u" | "--set-upstream");
        }
        names += 1;
        plain(a) && (names > 1 || !a.contains('/'))
    })
}

/// A fetch target is the public web: `http(s)` to a named host. An IP literal,
/// a bare or local name, or userinfo is not.
fn public_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once(':').map_or(authority, |(h, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            authority
        }
    });
    let tld = host.rsplit('.').next().unwrap_or_default();
    host.contains('.')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
        && (tld.bytes().all(|b| b.is_ascii_alphabetic()) || tld.starts_with("xn--"))
        && !matches!(
            tld,
            "local" | "localhost" | "internal" | "lan" | "home" | "arpa" | "corp"
        )
}

/// `git`'s subcommand, or the tool's first argument.
fn sub(w: &[String]) -> &str {
    w.get(1).map_or("", String::as_str)
}

/// The only `git checkout` and `git switch` forms that cannot overwrite files:
/// a branch and a path look alike, so just branch creation and a plain switch.
fn safe_branch_op(w: &[String]) -> bool {
    let names = |from: usize, max: usize| {
        let n = w.len().saturating_sub(from);
        (1..=max).contains(&n) && w[from..].iter().all(|a| !a.starts_with('-'))
    };
    match (sub(w), w.get(2).map(String::as_str)) {
        ("checkout", Some("-b")) | ("switch", Some("-c")) => names(3, 2),
        ("switch", _) => names(2, 1),
        _ => false,
    }
}

fn destructive(w: &[String]) -> bool {
    let (head, sub) = (w[0].as_str(), sub(w));
    DESTRUCTIVE_CMD.is_match(head)
        || (head == "git" && flag(w, |a| a == "--no-verify"))
        || (head == "git" && sub == "commit" && flag(w, |a| short(a, "n")))
        || (head == "git" && sub == "remote" && w.len() > 2 && w[2..] != ["-v"])
        || flag(w, |a| {
            a == "--force" || a == "--hard" || (head == "git" && a == "-f")
        })
        || (head == "git" && matches!(sub, "reset" | "clean" | "restore" | "rebase" | "stash"))
        || (head == "git" && matches!(sub, "checkout" | "switch") && !safe_branch_op(w))
        || (head == "git" && sub == "push" && !closed_push(w))
        || (matches!(
            head,
            "gh" | "glab" | "kubectl" | "oc" | "docker" | "helm" | "terraform"
        ) && w.iter().skip(1).take(3).any(|a| {
            matches!(
                a.as_str(),
                "delete" | "destroy" | "uninstall" | "remove" | "rm" | "prune"
            )
        }))
        || (head == "git" && sub == "branch" && flag(w, |a| matches!(a, "-D" | "-d" | "--delete")))
}

/// One `curl`: whether it sends data, and its URLs. `None` for any flag outside
/// the allow-list (read-only flags, plus the upload flags below), so `-K`,
/// `-o`/`-O` and anything unknown are never approved.
fn curl_parse(w: &[String]) -> Option<(bool, Vec<&str>)> {
    const UPLOAD: &str = "dFTX";
    const VALUE_LONG: &[&str] = &["request", "header", "json", "form", "upload-file"];
    let (mut sends, mut urls) = (false, vec![]);
    let mut args = w[1..].iter();
    while let Some(a) = args.next() {
        if let Some(long) = a.strip_prefix("--") {
            let (name, attached) = long
                .split_once('=')
                .map_or((long, false), |(n, _)| (n, true));
            if matches!(
                name,
                "silent" | "show-error" | "location" | "fail" | "head" | "include" | "verbose"
            ) {
                continue;
            }
            if !(name.starts_with("data") || VALUE_LONG.contains(&name)) {
                return None;
            }
            sends |= name != "header";
            if !attached {
                args.next()?;
            }
        } else if a.starts_with('-') && a.len() > 1 {
            for (i, c) in a[1..].char_indices() {
                if "sSLfIiv46".contains(c) {
                    continue;
                }
                if !(UPLOAD.contains(c) || c == 'H') {
                    return None;
                }
                sends |= c != 'H';
                if a[i + 2..].is_empty() {
                    args.next()?;
                }
                break;
            }
        } else {
            urls.push(a.as_str());
        }
    }
    (!urls.is_empty() && urls.iter().all(|u| public_url(u))).then_some((sends, urls))
}

/// Remote writes are a closed list of forms: a plain `git push`, hosted-forge
/// verbs, a publish, and a curl that sends data to a public URL. Every other
/// remote tool (ssh, rsync, docker, kubectl, terraform, ...) is unrecognised.
fn remote_write(w: &[String]) -> bool {
    let (head, sub) = (w[0].as_str(), sub(w));
    let verb = w.get(2).map_or("", String::as_str);
    let gh = head == "gh"
        && (matches!(
            (sub, verb),
            (
                "pr" | "issue",
                "create" | "comment" | "edit" | "close" | "reopen" | "ready" | "review"
            ) | ("pr", "merge")
                | ("release", "create")
                | ("workflow", "run")
                | ("run", "rerun" | "cancel")
        ) && !flag(w, |a| a == "--admin"));
    (head == "curl" && curl_parse(w).is_some_and(|(sends, _)| sends))
        || gh
        || head == "jira"
        || (head == "git" && matches!(sub, "push" | "remote"))
        || (matches!(head, "npm" | "cargo" | "pnpm" | "yarn") && sub == "publish")
        || (head == "twine" && sub == "upload")
}

fn web_read(w: &[String]) -> bool {
    let (head, sub, verb) = (w[0].as_str(), sub(w), w.get(2).map_or("", String::as_str));
    (head == "curl" && curl_parse(w).is_some_and(|(sends, _)| !sends))
        || (head == "gh"
            && (matches!(
                (sub, verb),
                (
                    "pr" | "issue",
                    "view" | "list" | "status" | "checks" | "diff"
                ) | ("run" | "repo" | "release", "view" | "list")
            ) || (sub == "api" && !flag(w, gh_api_writes))))
}

fn gh_api_writes(a: &str) -> bool {
    let name = a.split('=').next().unwrap_or_default();
    matches!(name, "--method" | "--field" | "--raw-field" | "--input")
        || (!a.starts_with("--") && short(a, "XfF"))
}

/// Long options a read command may carry; anything else (`--output`, `--pre`,
/// `--compress-program`, `--set`, `--no-index`, ...) is not judged a read.
const READ_LONG: &[&str] = &[
    "help",
    "version",
    "color",
    "line-number",
    "count",
    "include",
    "exclude",
    "exclude-dir",
    "type",
    "glob",
    "hidden",
    "stat",
    "oneline",
    "name-only",
    "name-status",
    "porcelain",
    "short",
    "all",
    "graph",
    "format",
    "pretty",
    "since",
    "until",
    "author",
    "max-count",
    "follow",
    "recursive",
    "ignore-case",
    "context",
    "lines",
    "bytes",
    "max-depth",
    "cached",
    "staged",
    "files-with-matches",
    "fixed-strings",
    "word-regexp",
    "invert-match",
    "only-matching",
    "human-readable",
    "summarize",
    "total",
];

fn local_read(w: &[String]) -> bool {
    let (head, sub) = (w[0].as_str(), sub(w));
    let positional = w[1..].iter().filter(|a| !a.starts_with('-')).count();
    let harmless = w[1..].iter().all(|a| {
        a.strip_prefix("--").is_none_or(|l| {
            l.is_empty() || READ_LONG.contains(&l.split('=').next().unwrap_or_default())
        })
    }) && !(head == "uniq" && positional > 1)
        && !(matches!(head, "sort" | "tree") && flag(w, |a| short(a, "o")))
        && !(head == "date" && flag(&w[1..], |a| !a.starts_with('+')))
        && !(head == "hostname" && w.len() > 1)
        && !(head == "file" && flag(w, |a| short(a, "Cm")));
    (READ_CMD.is_match(head) && harmless)
        || (head == "git"
            && matches!(
                sub,
                "status" | "diff" | "log" | "show" | "blame" | "rev-parse" | "ls-files"
            )
            && harmless)
        || (head == "git" && sub == "branch" && w[2..].iter().all(|a| a.starts_with('-')))
        || (head == "rg" && harmless)
        || (head == "find"
            && !flag(w, |a| {
                matches!(a, "-exec" | "-execdir" | "-delete" | "-ok")
                    || a.starts_with("-fprint")
                    || a.starts_with("-fls")
            }))
}

fn local_write(w: &[String]) -> bool {
    let (head, sub) = (w[0].as_str(), sub(w));
    // An option that names a program, config or directory to run is not judged.
    // Matched on the name with its dashes stripped, so `-exec`, `--exec` and
    // `-exec=x` are one entry.
    let runs_other = flag(&w[1..], |a| {
        let name = a
            .split('=')
            .next()
            .unwrap_or_default()
            .trim_start_matches('-');
        a.starts_with('-')
            && (matches!(
                name,
                "exec"
                    | "toolexec"
                    | "vettool"
                    | "modfile"
                    | "overlay"
                    | "receive-pack"
                    | "manifest-path"
                    | "config"
                    | "rootdir"
                    | "basetemp"
                    | "justfile"
                    | "makefile"
                    | "file"
                    | "prefix"
                    | "C"
            ) || (!a.starts_with("--") && a.starts_with("-C"))
                || (matches!(head, "make" | "just") && short(a, "Cf")))
    });
    if runs_other {
        return false;
    }
    // A task runner runs every target it is given: each must be an allowed one.
    let positional = |from: usize| w[from..].iter().filter(|a| !a.starts_with('-'));
    let target = |t: &String| {
        matches!(
            t.as_str(),
            "check" | "test" | "tests" | "fmt" | "format" | "lint" | "build"
        )
    };
    let script_ok = |t: &String| {
        matches!(
            t.as_str(),
            "test" | "lint" | "format" | "fmt" | "typecheck" | "check"
        )
    };
    (head == "git" && matches!(sub, "add" | "commit" | "switch" | "checkout" | "merge"))
        || (head == "cargo"
            && matches!(
                sub,
                "test" | "nextest" | "check" | "clippy" | "fmt" | "build" | "doc"
            ))
        || (matches!(head, "just" | "make")
            && positional(1).next().is_some()
            && positional(1).all(target))
        || (matches!(head, "npm" | "pnpm" | "yarn" | "bun")
            && (sub == "test"
                || sub == "run" && positional(2).next().is_some() && positional(2).all(script_ok)))
        || (head == "go" && matches!(sub, "test" | "vet" | "fmt" | "build"))
        || LOCAL_WRITE_CMD.is_match(head)
}

fn classify_piece(w: &[String]) -> (Class, String) {
    let joined = w.join(" ");
    let class = if PRIVILEGE.is_match(&w[0]) {
        Class::Privilege
    } else if CREDENTIALS.is_match(&joined) {
        Class::Credentials
    } else if w[0] == "cd" {
        Class::LocalRead
    } else if destructive(w) {
        Class::Destructive
    } else if remote_write(w) {
        Class::RemoteWrite
    } else if web_read(w) {
        Class::WebRead
    } else if local_read(w) {
        Class::LocalRead
    } else if local_write(w) {
        Class::LocalWrite
    } else {
        Class::Unknown
    };
    let strict = matches!(class, Class::LocalWrite | Class::RemoteWrite) || w[0] == "cd";
    let judged = matches!(
        class,
        Class::LocalRead | Class::WebRead | Class::LocalWrite | Class::RemoteWrite
    );
    if judged && !args_ok(w, strict) {
        return (
            Class::Destructive,
            format!("path outside the project: {joined}"),
        );
    }
    (class, joined)
}

/// Classify a prompt by the riskiest thing in it. Returns the class and a
/// short reason naming what decided it.
pub fn classify(p: &Prompt) -> (Class, String) {
    if let Some(url) = &p.fetch_url {
        return if CREDENTIALS.is_match(url) {
            (Class::Credentials, "fetch URL names a credential".into())
        } else if !public_url(url) {
            (
                Class::Unknown,
                "fetch is not http(s) to a public host".into(),
            )
        } else {
            (Class::WebRead, "web fetch".into())
        };
    }
    if let Some(path) = &p.edit_path {
        return if CREDENTIALS.is_match(path) {
            (Class::Credentials, format!("edit of {path}"))
        } else if protected(path) {
            (
                Class::Destructive,
                format!("edit outside the project: {path}"),
            )
        } else {
            (Class::LocalWrite, "file edit".into())
        };
    }
    let Some(cmd) = &p.command else {
        return (
            Class::Unknown,
            "no command, path or URL could be read from the prompt".into(),
        );
    };
    if CREDENTIALS.is_match(cmd) {
        return (Class::Credentials, "command touches credentials".into());
    }
    let pieces = match split_command(cmd) {
        Ok(p) => p,
        Err(why) => return (Class::Unknown, why.into()),
    };
    let classes: Vec<_> = pieces.iter().map(|w| classify_piece(w)).collect();
    // One unrecognised piece makes the whole command unrecognised.
    if let Some((_, piece)) = classes.iter().find(|(c, _)| *c == Class::Unknown) {
        return (Class::Unknown, format!("unrecognised piece: {piece}"));
    }
    classes
        .into_iter()
        .max_by_key(|(c, _)| *c)
        .map_or((Class::LocalRead, "only cd".into()), |(c, piece)| {
            (c, format!("{}: {piece}", c.name()))
        })
}

pub fn decide(grant: &Grant, p: &Prompt) -> Decision {
    let (class, why) = classify(p);
    let hold = |reason: String| Decision {
        approve: false,
        class,
        reason,
    };
    if p.keys.is_none() {
        return hold(p.why_no_keys.clone());
    }
    if class == Class::Unknown {
        return hold(format!("not recognised ({why})"));
    }
    if class.floor() && !grant.lift_floor {
        return hold(format!("safety floor: {} ({why})", class.name()));
    }
    if !grant.allow.contains(&class) {
        return hold(format!("{} is not in your grant ({why})", class.name()));
    }
    Decision {
        approve: true,
        class,
        reason: why,
    }
}

#[cfg(test)]
#[path = "approve_tests.rs"]
mod tests;
