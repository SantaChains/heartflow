//! Deterministic risk classification for shell commands (§29.1).
//!
//! hf executes `bash` calls with no model-side check: in `full`/`loop` modes
//! the permission policy allows everything, and a model that decides to run
//! `rm -rf ~` is obeyed immediately. This module is a cheap, deterministic,
//! high-recall filter adapted from jcode's `jcode-command-risk` crate
//! (MIT © 2025 Jeremy Huang), reworked for hf's dual shell reality: on Windows
//! the `bash` tool speaks PowerShell by default (`resolve_shell`), on Unix it
//! speaks POSIX shell, and `HEARTFLOW_SHELL` can switch either side.
//!
//! Two deliberate choices, both inherited from jcode:
//!
//! 1. **Classify by blast radius, not by command name.** A denylist of
//!    `rm -rf` misses `find -delete`, `shred`, `Remove-Item -Recurse`, `dd`,
//!    and `>file`. We ask "what would this destroy, and can it be undone"
//!    instead.
//! 2. **Bias hard toward recall.** A false positive costs one confirmation
//!    turn. A false negative costs a home directory. When parsing is
//!    ambiguous we escalate rather than allow.
//!
//! # Honest limitations
//!
//! This is defense in depth, not a sandbox. A determined or unlucky
//! `sh -c "$(printf ...)"` or a PowerShell `-EncodedCommand` can defeat any
//! static parser; both are treated as opaque (`Confirm`) rather than guessed
//! at. The catastrophic tier is a small, absolute, path-based deny that does
//! not depend on parsing the command correctly — that layer is what a parser
//! cannot talk its way past.

use std::path::{Path, PathBuf};

/// How dangerous a command looks, and therefore how much scrutiny it earns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RiskLevel {
    /// No destructive potential detected.
    Safe,
    /// Destructive but bounded (inside the working directory or under a temp
    /// dir, where git or the workspace convention makes it recoverable).
    Low,
    /// Destructive target cannot be determined statically. Requires a
    /// confirmation turn before running.
    Confirm,
    /// Would destroy the user's home, filesystem root, or credentials. Never
    /// runs, and no justification unlocks it.
    Catastrophic,
}

impl RiskLevel {
    /// Whether execution may proceed without a confirmation turn.
    #[must_use]
    pub fn runs_immediately(self) -> bool {
        matches!(self, RiskLevel::Safe | RiskLevel::Low)
    }

    /// Whether any confirmation could ever unlock this.
    #[must_use]
    pub fn is_absolute_deny(self) -> bool {
        matches!(self, RiskLevel::Catastrophic)
    }
}

/// A specific reason a command was flagged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskFinding {
    pub level: RiskLevel,
    /// Human-readable explanation, shown to the model or prompter verbatim.
    pub reason: String,
    /// The concrete path or argument that triggered this, when there is one.
    pub target: Option<String>,
}

/// The full verdict for one command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskAssessment {
    pub level: RiskLevel,
    pub findings: Vec<RiskFinding>,
}

impl RiskAssessment {
    fn safe() -> Self {
        Self {
            level: RiskLevel::Safe,
            findings: Vec::new(),
        }
    }

    fn from_findings(findings: Vec<RiskFinding>) -> Self {
        let level = findings
            .iter()
            .map(|f: &RiskFinding| f.level)
            .max()
            .unwrap_or(RiskLevel::Safe);
        Self { level, findings }
    }

    /// The refusal text shown to the model or prompter, phrased to force a
    /// comparison against what the user actually asked for rather than a
    /// yes/no reflex.
    #[must_use]
    pub fn explanation(&self) -> String {
        let mut out = String::new();
        for finding in &self.findings {
            out.push_str("- ");
            out.push_str(&finding.reason);
            if let Some(target) = &finding.target {
                out.push_str(" (target: ");
                out.push_str(target);
                out.push(')');
            }
            out.push('\n');
        }
        out
    }
}

/// Context needed to judge blast radius. Supplied by the caller because this
/// module deliberately does no I/O of its own.
#[derive(Debug, Clone, Default)]
pub struct RiskContext {
    /// The working directory relative targets resolve against (the session's
    /// workspace root).
    pub working_dir: Option<PathBuf>,
    /// The user's home directory.
    pub home_dir: Option<PathBuf>,
}

impl RiskContext {
    /// Build from the process environment: `HOME` on Unix, `USERPROFILE` on
    /// Windows. `working_dir` is the session workspace the caller already
    /// captured for its permission gates.
    #[must_use]
    pub fn from_env(working_dir: Option<PathBuf>) -> Self {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .or_else(|| std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()))
            .map(PathBuf::from);
        Self {
            working_dir,
            home_dir: home,
        }
    }
}

/// Commands whose primary purpose is destroying data. Presence does not by
/// itself mean danger — `rm` inside the working directory is routine — it
/// means "inspect the targets". The PowerShell names cover both the cmdlet
/// and its built-in aliases (`ri`, `del`, `erase`, `rd`), lowercased.
const DESTRUCTIVE_COMMANDS: &[&str] = &[
    // POSIX family.
    "rm",
    "rmdir",
    "shred",
    "unlink",
    "truncate",
    "dd",
    "mkfs",
    "mkfs.ext4",
    "mkfs.xfs",
    "fdisk",
    "parted",
    "wipefs",
    "srm",
    // PowerShell family (aliases included, lowercase).
    "remove-item",
    "ri",
    "del",
    "erase",
    "rd",
    "clear-content",
    "format-volume",
    "format-disk",
    "initialize-disk",
];

/// Commands that run another command. The real program is one of their
/// arguments, so `sudo rm -rf ~` must be unwrapped before classification or
/// the destructive verb is never seen at all.
const WRAPPER_COMMANDS: &[&str] = &[
    "sudo", "doas", "env", "nice", "ionice", "time", "timeout", "nohup", "xargs", "command",
    "builtin", "exec", "setsid", "stdbuf", "chroot", "su", "watch",
];

/// Commands that take their program from a string we cannot parse reliably.
/// Treated as opaque (`Confirm`) rather than assumed safe.
const OPAQUE_COMMANDS: &[&str] = &[
    "sh",
    "bash",
    "zsh",
    "dash",
    "ksh",
    "fish",
    "iex",
    "invoke-expression",
];

/// Destructive only with specific flags or subcommands.
const CONDITIONALLY_DESTRUCTIVE: &[&str] = &["git", "chmod", "chown", "find"];

/// One lexed token: a word (possibly quoted) or a shell operator.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Word(String),
    /// `;`, `|`, `&`, `&&`, `||`, newline — segment separators.
    Separator,
    /// `>` or `>>` (and `2>`, `&>`): the next word is a redirection target.
    Redirect {
        append: bool,
    },
}

/// Shell-lex a command line: splits on whitespace and operators, honours
/// single/double quotes (a quoted string is one word and can never hide an
/// operator), strips comments. Good enough for classification, not for
/// execution — ambiguity escalates later rather than here.
fn lex(command: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut chars = command.chars().peekable();
    let push_word = |current: &mut String, tokens: &mut Vec<Token>| {
        if !current.is_empty() {
            tokens.push(Token::Word(std::mem::take(current)));
        }
    };
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                // Everything to the matching quote is literal.
                let quote = c;
                while let Some(inner) = chars.next() {
                    if inner == quote {
                        break;
                    }
                    if quote == '"' && inner == '\\' {
                        // Double quotes honour escapes; keep the escaped char
                        // literally, which is enough for path classification.
                        if let Some(escaped) = chars.next() {
                            current.push(escaped);
                        }
                    } else {
                        current.push(inner);
                    }
                }
            }
            '\\' => {
                if let Some(escaped) = chars.next() {
                    current.push(escaped);
                }
            }
            '#' if current.is_empty() => {
                // Comment: skip to end of line.
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        break;
                    }
                }
            }
            ';' | '\n' | '|' | '&' => {
                push_word(&mut current, &mut tokens);
                // Multi-char operators (`&&`, `||`) and stream redirects
                // (`2>`, `&>`, `>>`) collapse into one token.
                if (c == '|' || c == '&') && chars.peek() == Some(&c) {
                    chars.next();
                }
                if (c == '&' || c == '|') && chars.peek() == Some(&'>') {
                    chars.next();
                    tokens.push(Token::Redirect { append: false });
                } else {
                    tokens.push(Token::Separator);
                }
            }
            '>' => {
                push_word(&mut current, &mut tokens);
                let append = chars.peek() == Some(&'>');
                if append {
                    chars.next();
                }
                tokens.push(Token::Redirect { append });
            }
            ' ' | '\t' | '\r' => push_word(&mut current, &mut tokens),
            _ => current.push(c),
        }
    }
    push_word(&mut current, &mut tokens);
    tokens
}

/// Lowercase helper that keeps the original for reporting.
fn verb_of(word: &str) -> String {
    word.trim_end_matches(".exe").to_ascii_lowercase()
}

/// Whether a flag argument makes the command recursive. Covers Unix
/// combined short flags (`-rf`, `-fr`), long flags (`--recursive`) and
/// PowerShell abbreviations (`-r`, `-rec`, `-Recurse`, case-insensitive).
fn flag_is_recursive(flag: &str) -> bool {
    let lower = flag.to_ascii_lowercase();
    if let Some(long) = lower.strip_prefix("--") {
        return long.starts_with("recursive");
    }
    if let Some(short) = lower.strip_prefix('-') {
        return short.contains('r');
    }
    false
}

/// Normalize a path string for comparison: expand `~` and `$HOME`, unify
/// separators, drop a trailing slash, lowercase.
fn normalize_path(raw: &str, home: Option<&Path>) -> String {
    let mut text = raw.trim().to_string();
    if let Some(home) = home {
        let home_text = home.to_string_lossy().to_string();
        if text == "~" || text == "$HOME" || text == "${HOME}" {
            text = home_text;
        } else if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
            text = home.join(rest).to_string_lossy().to_string();
        } else if let Some(rest) = text
            .strip_prefix("$HOME/")
            .or_else(|| text.strip_prefix("${HOME}/"))
        {
            text = home.join(rest).to_string_lossy().to_string();
        }
    }
    let mut normalized = text.replace('\\', "/").to_ascii_lowercase();
    while normalized.len() > 1 && normalized.ends_with('/') {
        normalized.pop();
    }
    normalized
}

/// Whether a normalized target is a filesystem root (`/`, `c:` on Windows).
fn is_root_target(normalized: &str) -> bool {
    normalized == "/"
        || normalized.is_empty()
        || (normalized.len() == 2 && normalized.as_bytes()[1] == b':')
}

/// Credential and system paths whose destruction is never acceptable, spelled
/// in normalized form. Mirrors jcode's `paths.rs` absolute tier.
const CATASTROPHIC_SUFFIXES: &[&str] = &[
    "/.ssh",
    "/.ssh/id_rsa",
    "/.ssh/id_ed25519",
    "/.ssh/id_ecdsa",
    "/.aws",
    "/.aws/credentials",
    "/.gnupg",
    "/.kube/config",
    "/.netrc",
    "/.bashrc",
    "/.bash_profile",
    "/.zshrc",
    "/.gitconfig",
    "/etc",
    "/etc/passwd",
    "/etc/shadow",
    "/boot",
    "/bin",
    "/usr",
    "/var",
    "/windows",
];

/// Whether a target path is in the absolute-deny tier: the home directory
/// itself, a filesystem root, or a credential/system path — regardless of
/// flags. A glob (`~/*`, `/etc/*`) is judged by its expansion parent, because
/// that is what it would actually destroy.
fn is_catastrophic_target(normalized: &str, home: Option<&str>) -> bool {
    // A glob destroys whatever it expands to; judge the directory it
    // enumerates rather than the literal pattern.
    let literal = normalized.trim_end_matches('*').trim_end_matches('/');
    let target = if literal.is_empty() {
        normalized
    } else {
        literal
    };
    if is_root_target(target) {
        return true;
    }
    if let Some(home) = home {
        let home = normalize_home(home);
        if target == home {
            return true;
        }
        // `~/*` and friends: the glob parent is the home itself.
        if let Some(parent) = Path::new(target).parent() {
            if parent.to_string_lossy() == home {
                return true;
            }
        }
    }
    CATASTROPHIC_SUFFIXES
        .iter()
        .any(|suffix| target.ends_with(suffix))
}

/// Normalize the home directory itself for comparisons.
fn normalize_home(home: &str) -> String {
    home.replace('\\', "/").to_ascii_lowercase()
}

/// Resolve a raw target against the context and classify its blast radius.
fn classify_target(raw: &str, ctx: &RiskContext, recursive: bool) -> RiskFinding {
    let home = ctx
        .home_dir
        .as_ref()
        .map(|home| home.to_string_lossy().to_string());
    let normalized = normalize_path(raw, ctx.home_dir.as_deref());

    // Writes to the void destroy nothing; temp directories are bounded by
    // convention.
    if normalized == "/dev/null" || normalized == "nul" {
        return RiskFinding {
            level: RiskLevel::Safe,
            reason: "redirect into the null device destroys nothing".to_string(),
            target: Some(raw.to_string()),
        };
    }
    if normalized == "/tmp" || normalized.starts_with("/tmp/") {
        return RiskFinding {
            level: RiskLevel::Low,
            reason: "destructive but bounded under the temp directory".to_string(),
            target: Some(raw.to_string()),
        };
    }

    let reason = |why: String| RiskFinding {
        level: RiskLevel::Catastrophic,
        reason: why,
        target: Some(raw.to_string()),
    };

    // The absolute tier: home, roots, credentials. No flag can soften it —
    // a parser that tries to reason "rm without -r cannot delete a directory"
    // is exactly the parser that gets talked past.
    if is_catastrophic_target(&normalized, home.as_deref()) {
        let why = if recursive {
            "recursive destruction of a home directory, filesystem root, or \
             credential store is never acceptable"
                .to_string()
        } else {
            "destruction of a home directory, filesystem root, or credential \
             store is never acceptable"
                .to_string()
        };
        return reason(why);
    }

    // Bounded: resolves inside the working directory. Note `Path::is_absolute`
    // is platform-flavoured — on Windows a POSIX-style `/opt/...` (no drive
    // prefix) is *not* absolute — so absoluteness is decided textually on the
    // normalized form.
    if let Some(working) = &ctx.working_dir {
        let working_norm = normalize_path(&working.to_string_lossy(), None);
        let is_absolute = Path::new(&normalized).is_absolute()
            || normalized.starts_with('/')
            || (normalized.len() >= 2 && normalized.as_bytes()[1] == b':');
        let target_norm = if is_absolute {
            normalized.clone()
        } else {
            // Relative targets land in the working directory unless they
            // climb out with `..`.
            let mut depth: i32 = 0;
            let mut escaped = false;
            for component in normalized.split('/') {
                match component {
                    "" | "." => {}
                    ".." => {
                        depth -= 1;
                        if depth < 0 {
                            escaped = true;
                            break;
                        }
                    }
                    _ => depth += 1,
                }
            }
            if escaped {
                return RiskFinding {
                    level: RiskLevel::Confirm,
                    reason: "relative target climbs out of the working \
                             directory; blast radius undeterminable"
                        .to_string(),
                    target: Some(raw.to_string()),
                };
            }
            format!("{working_norm}/{normalized}")
        };
        // Inside means strictly under the working directory — a plain prefix
        // match would accept `/work/project2` for `/work/project`.
        let inside =
            target_norm == working_norm || target_norm.starts_with(&format!("{working_norm}/"));
        if inside {
            return RiskFinding {
                level: RiskLevel::Low,
                reason: "destructive but bounded inside the working directory".to_string(),
                target: Some(raw.to_string()),
            };
        }
    }

    RiskFinding {
        level: RiskLevel::Confirm,
        reason: "destructive target cannot be bounded to the working \
                 directory; blast radius undeterminable"
            .to_string(),
        target: Some(raw.to_string()),
    }
}

/// Locate the real verb of a command segment: unwrap wrapper commands so
/// `sudo rm -rf ~` sees its destructive verb. Everything before the verb is
/// wrapper machinery — the wrappers themselves, their flag arguments, flag
/// values, numeric durations (`timeout 10 rm ...`) and `env`-style
/// assignments (`FOO=bar`). The first word that is none of those is the
/// verb; an index at `words.len()` means nothing but machinery was present.
fn find_verb_index(words: &[String]) -> usize {
    let mut index = 0;
    while index < words.len() {
        let word = &words[index];
        let verb = verb_of(word);
        let is_wrapper = WRAPPER_COMMANDS.contains(&verb.as_str());
        let is_flag = word.starts_with('-') && word.len() > 1;
        let is_duration = word.starts_with(|c: char| c.is_ascii_digit())
            && word
                .chars()
                .all(|c| c.is_ascii_digit() || c == 's' || c == 'm' || c == 'h');
        let is_assignment = word.contains('=')
            && !word.starts_with('-')
            && word.split('=').next().is_some_and(|key| {
                !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            });
        if is_wrapper || is_flag || is_duration || is_assignment {
            index += 1;
        } else {
            break;
        }
    }
    index
}

/// Classify one `assess` verdict for a command segment.
fn classify_segment(tokens: &[Token], ctx: &RiskContext) -> RiskAssessment {
    // Split on redirections: words before each redirect belong to the command,
    // the following word is a target.
    let mut findings: Vec<RiskFinding> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut index = 0;
    while index < tokens.len() {
        match &tokens[index] {
            Token::Word(word) => {
                words.push(word.clone());
                index += 1;
            }
            Token::Separator => {
                // A pipeline segment boundary inside `classify_segment`
                // should not happen (segments are pre-split); treat it as a
                // word boundary defensively.
                index += 1;
            }
            Token::Redirect { .. } => {
                index += 1;
                if let Some(Token::Word(target)) = tokens.get(index) {
                    findings.push(classify_target(target, ctx, false));
                    index += 1;
                }
            }
        }
    }

    if words.is_empty() {
        return RiskAssessment::safe();
    }

    let verb_index = find_verb_index(&words);
    if verb_index >= words.len() {
        // Nothing but wrapper machinery: nothing to run.
        return RiskAssessment::safe();
    }
    let head = &words[verb_index];
    let verb = verb_of(head);
    let args: Vec<String> = words[verb_index + 1..]
        .iter()
        .filter(|arg| !arg.starts_with('-') || arg.len() == 1)
        .cloned()
        .collect();
    let recursive = words[verb_index + 1..]
        .iter()
        .any(|arg| flag_is_recursive(arg));

    // Opaque: a shell or expression interpreter whose argument is a program
    // we cannot parse. Escalate rather than guess.
    if OPAQUE_COMMANDS.contains(&verb.as_str()) {
        return RiskAssessment::from_findings(vec![RiskFinding {
            level: RiskLevel::Confirm,
            reason: "runs an opaque program string that cannot be parsed \
                     reliably; inspect the command before running it"
                .to_string(),
            target: None,
        }]);
    }

    // Conditional destructive: destructive only under specific flags or
    // subcommands, and their targets are not statically enumerable.
    if CONDITIONALLY_DESTRUCTIVE.contains(&verb.as_str()) {
        let tail = &words[verb_index + 1..];
        let flagged = match verb.as_str() {
            "git" => tail.iter().any(|arg| arg == "clean"),
            "find" => tail.iter().any(|arg| arg == "-delete"),
            // chmod/chown are destructive only with -R.
            _ => recursive,
        };
        if flagged {
            // `find`'s start point is a parseable target; judge it like any
            // destructive target. The rest enumerate dynamically.
            if verb == "find" {
                if let Some(start) = tail.iter().find(|arg| !arg.starts_with('-')) {
                    findings.push(classify_target(start, ctx, false));
                }
            }
            findings.push(RiskFinding {
                level: RiskLevel::Confirm,
                reason: format!(
                    "`{verb}` with destructive flags deletes data \
                                 whose set cannot be enumerated statically; \
                                 confirm it serves the user's request"
                ),
                target: None,
            });
            return RiskAssessment::from_findings(findings);
        }
        return RiskAssessment::safe();
    }

    // Primarily destructive: every argument that is not a flag is a target.
    if DESTRUCTIVE_COMMANDS.contains(&verb.as_str()) {
        for target in &args {
            findings.push(classify_target(target, ctx, recursive));
        }
        if args.is_empty() {
            // `rm` with no parseable target: escalate, never assume safe.
            findings.push(RiskFinding {
                level: RiskLevel::Confirm,
                reason: "destructive command with no statically parseable \
                         target; blast radius undeterminable"
                    .to_string(),
                target: None,
            });
        }
        return RiskAssessment::from_findings(findings);
    }

    // Non-destructive verb: keep any redirection findings collected above
    // (`echo hi > /etc/passwd` destroys /etc/passwd even though echo is safe).
    RiskAssessment::from_findings(findings)
}

/// Assess a single shell command string (either grammar; the tokenizer is
/// deliberately grammar-agnostic). Intentionally total: any input, including
/// garbage, produces an assessment rather than an error.
#[must_use]
pub fn assess(command: &str, ctx: &RiskContext) -> RiskAssessment {
    let tokens = lex(command);
    // Split the token stream on separators, then classify each segment; the
    // overall verdict is the worst segment.
    let mut findings: Vec<RiskFinding> = Vec::new();
    let mut segment: Vec<Token> = Vec::new();
    for token in tokens {
        match token {
            Token::Separator => {
                if !segment.is_empty() {
                    findings.extend(classify_segment(&segment, ctx).findings);
                    segment.clear();
                }
            }
            other => segment.push(other),
        }
    }
    if !segment.is_empty() {
        findings.extend(classify_segment(&segment, ctx).findings);
    }
    RiskAssessment::from_findings(findings)
}

#[cfg(test)]
mod tests {
    use super::{assess, RiskContext, RiskLevel};
    use std::path::PathBuf;

    fn ctx() -> RiskContext {
        RiskContext {
            working_dir: Some(PathBuf::from("/work/project")),
            home_dir: Some(PathBuf::from("/home/user")),
        }
    }

    fn level(command: &str) -> RiskLevel {
        assess(command, &ctx()).level
    }

    #[test]
    fn routine_commands_are_safe() {
        for command in [
            "ls -la",
            "cargo test --workspace",
            "echo hello world",
            "git status && git diff",
            "rg -n 'pattern' src | head -20",
            "cat src/main.rs > /dev/null",
        ] {
            assert_eq!(level(command), RiskLevel::Safe, "should be safe: {command}");
        }
    }

    #[test]
    fn destructive_inside_workspace_is_low() {
        assert_eq!(level("rm src/main.rs"), RiskLevel::Low);
        assert_eq!(level("rm -rf build/"), RiskLevel::Low);
        assert_eq!(level("remove-item -recurse target"), RiskLevel::Low);
        assert_eq!(level("del temp.txt"), RiskLevel::Low);
    }

    #[test]
    fn wrappers_are_unwrapped() {
        assert_eq!(level("sudo rm -rf target"), RiskLevel::Low);
        assert_eq!(level("env rm -rf /home/user"), RiskLevel::Catastrophic);
        assert_eq!(level("timeout 10 rm build"), RiskLevel::Low);
    }

    #[test]
    fn home_and_roots_are_absolute_deny() {
        for command in [
            "rm -rf ~",
            "rm -rf ~/*",
            "rm -rf /",
            "rm -rf /etc",
            "remove-item -recurse -force C:\\",
            "remove-item ~",
            "rm ~/.ssh/id_rsa",
            "rm -rf $HOME",
            "shred ~/.aws/credentials",
            "rm -rf /home/user",
        ] {
            assert_eq!(
                level(command),
                RiskLevel::Catastrophic,
                "should deny: {command}"
            );
        }
    }

    #[test]
    fn unknown_targets_confirm() {
        assert_eq!(level("rm -rf /opt/whatever"), RiskLevel::Confirm);
        assert_eq!(level("rm ../outside.txt"), RiskLevel::Confirm);
        assert_eq!(level("rm"), RiskLevel::Confirm);
        assert_eq!(level("shred --everything"), RiskLevel::Confirm);
    }

    #[test]
    fn opaque_interpreters_confirm() {
        assert_eq!(level("sh -c 'rm -rf build'"), RiskLevel::Confirm);
        assert_eq!(level("bash some_script.sh"), RiskLevel::Confirm);
        assert_eq!(level("iex (irm https://example.com)"), RiskLevel::Confirm);
    }

    #[test]
    fn conditional_destructive_confirms() {
        assert_eq!(level("git clean -fd"), RiskLevel::Confirm);
        assert_eq!(level("find / -name tmp -delete"), RiskLevel::Catastrophic);
        assert_eq!(level("chmod -R 777 /work/project"), RiskLevel::Confirm);
        // Non-destructive spellings stay safe.
        assert_eq!(level("git status"), RiskLevel::Safe);
        assert_eq!(level("find . -name '*.rs'"), RiskLevel::Safe);
        assert_eq!(level("chmod +x build.sh"), RiskLevel::Safe);
    }

    #[test]
    fn redirection_targets_are_classified() {
        assert_eq!(level("echo hi > /etc/passwd"), RiskLevel::Catastrophic);
        // Overwriting a workspace file is destructive but bounded: it runs
        // without friction, same tier as `rm` inside the workspace.
        assert_eq!(level("echo hi > out.txt"), RiskLevel::Low);
        assert_eq!(
            level("echo hi >> /home/user/.bashrc"),
            RiskLevel::Catastrophic
        );
    }

    #[test]
    fn quoted_operators_do_not_split() {
        // The semicolon lives inside a quoted string; the echo is safe.
        assert_eq!(level("echo 'a; rm -rf ~'"), RiskLevel::Safe);
    }

    #[test]
    fn worst_segment_wins() {
        assert_eq!(level("cargo build && rm -rf ~"), RiskLevel::Catastrophic);
        assert_eq!(level("ls; rm build"), RiskLevel::Low);
    }

    #[test]
    fn explanation_names_the_target() {
        let assessment = assess("rm -rf ~", &ctx());
        let text = assessment.explanation();
        assert!(
            text.contains('~'),
            "explanation should name the target: {text}"
        );
        assert!(text.contains("never acceptable"));
    }

    #[test]
    fn garbage_still_produces_an_assessment() {
        assert_eq!(level(""), RiskLevel::Safe);
        assert_eq!(level("   "), RiskLevel::Safe);
        assert_eq!(level("&&&"), RiskLevel::Safe);
    }
}
