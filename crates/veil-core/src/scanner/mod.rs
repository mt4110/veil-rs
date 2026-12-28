use crate::model::{Finding, FindingSpan, Position, Range, Rule};
use crate::scanner::jp_normalize::{
    contains_jp_normalizable_char, normalize_jp_text, NormalizationPolicy,
};
use crate::scoring::{calculate_score, grade_from_score, ScoreParams};
use ignore::WalkBuilder;
use rayon::prelude::*;
use std::collections::{HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use veil_config::Config;

use std::sync::atomic::{AtomicUsize, Ordering};

pub const BUILTIN_IGNORES: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    ".git",
    ".direnv",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
    ".tox",
    "coverage",
    ".nyc_output",
    ".next",
    ".nuxt",
    ".svelte-kit",
    ".terraform",
    ".terragrunt-cache",
];

pub struct ScanLimit {
    max: Option<usize>,
    counter: AtomicUsize,
}

impl ScanLimit {
    pub fn new(max: Option<usize>) -> Self {
        Self {
            max,
            counter: AtomicUsize::new(0),
        }
    }

    pub fn check(&self) -> bool {
        if let Some(max) = self.max {
            self.counter.load(Ordering::Relaxed) >= max
        } else {
            false
        }
    }

    pub fn try_add(&self, n: usize) -> bool {
        if let Some(max) = self.max {
            let prev = self.counter.fetch_add(n, Ordering::Relaxed);
            prev < max // Return true if we were below limit before adding
        } else {
            true
        }
    }

    pub fn current(&self) -> usize {
        self.counter.load(Ordering::Relaxed)
    }
}

pub(crate) mod jp_normalize;
pub mod result;
pub mod utils;
use result::ScanResult;

pub const RULE_ID_BINARY_FILE: &str = "BINARY_FILE";
pub const RULE_ID_MAX_FILE_SIZE: &str = "MAX_FILE_SIZE";
pub const RULE_ID_READ_ERROR: &str = "READ_ERROR";
pub const DEFAULT_MAX_FILE_COUNT: usize = 1_000_000;
pub const DEFAULT_MAX_FILE_SIZE_BYTES: u64 = 1_000_000;

pub fn scan_path(root: &Path, rules: &[Rule], config: &Config) -> ScanResult {
    let ignore_patterns = &config.core.ignore;
    let limit = ScanLimit::new(config.output.max_findings);

    // 1. Collect all valid paths first (sequential walk, usually fast enough)
    // Use ignore::WalkBuilder to respect .gitignore
    let file_limit = config.core.max_file_count.unwrap_or(DEFAULT_MAX_FILE_COUNT);

    let skipped_builtins =
        std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashSet::new()));
    let skipped_builtins_clone = skipped_builtins.clone();

    let mut builder = WalkBuilder::new(root);
    builder.filter_entry(move |entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_some_and(|ft| ft.is_dir()) {
            if let Some(name) = entry.file_name().to_str() {
                if BUILTIN_IGNORES.contains(&name) {
                    if let Ok(mut set) = skipped_builtins_clone.lock() {
                        set.insert(name.to_string());
                    }
                    return false;
                }
            }
        }
        true
    });

    let mut walk_error_count = 0usize;
    let mut entries = Vec::new();
    for entry in builder.build() {
        let Ok(entry) = entry else {
            walk_error_count += 1;
            continue;
        };
        if !entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            continue;
        }
        let path = entry.path();
        let path_str = path.to_string_lossy();
        // User configured ignores (veil.toml)
        if ignore_patterns
            .iter()
            .any(|pattern| path_str.contains(pattern))
        {
            continue;
        }
        entries.push(entry);
        if entries.len() >= file_limit {
            break;
        }
    }

    let total_files = entries.len();
    let file_limit_reached = total_files == file_limit;
    let scanned_counter = AtomicUsize::new(0);
    let skipped_counter = AtomicUsize::new(0);
    let max_file_size_counter = AtomicUsize::new(0);
    let read_error_counter = AtomicUsize::new(0);

    // 2. Process files in parallel
    let findings: Vec<Finding> = entries
        .par_iter()
        .flat_map(|entry| {
            if limit.check() {
                return Vec::new();
            }

            let file_findings = scan_file(entry.path(), rules, config, Some(&limit));

            let status = result::FileScanStatus::from_findings(&file_findings);
            let is_skipped = status != result::FileScanStatus::Scanned;
            if status == result::FileScanStatus::TooLarge {
                max_file_size_counter.fetch_add(1, Ordering::Relaxed);
            }
            if status == result::FileScanStatus::ReadError {
                read_error_counter.fetch_add(1, Ordering::Relaxed);
            }

            if is_skipped {
                skipped_counter.fetch_add(1, Ordering::Relaxed);
                Vec::new() // Do not return these as findings
            } else {
                scanned_counter.fetch_add(1, Ordering::Relaxed);
                file_findings
            }
        })
        .collect();

    ScanResult {
        findings,
        total_files,
        scanned_files: scanned_counter.load(Ordering::Relaxed),
        skipped_files: skipped_counter.load(Ordering::Relaxed) + walk_error_count,
        limit_reached: limit.check(),
        file_limit_reached,
        max_file_size_reached: max_file_size_counter.load(Ordering::Relaxed) > 0,
        read_error_reached: read_error_counter.load(Ordering::Relaxed) > 0 || walk_error_count > 0,
        builtin_skips: std::sync::Arc::into_inner(skipped_builtins)
            .unwrap_or_default()
            .into_inner()
            .unwrap_or_default(),
    }
}

pub fn scan_file(
    path: &Path,
    rules: &[Rule],
    config: &Config,
    limit: Option<&ScanLimit>,
) -> Vec<Finding> {
    let mut local_findings = Vec::new();
    let max_size = config
        .core
        .max_file_size
        .unwrap_or(DEFAULT_MAX_FILE_SIZE_BYTES);
    let file_size = std::fs::metadata(path).ok().map(|metadata| metadata.len());
    let oversized = file_size.is_some_and(|size| size > max_size);

    let score_params = ScoreParams::default();

    if let Ok(mut file) = File::open(path) {
        // Binary checks happen before max-size classification so large binary assets
        // remain ordinary binary skips instead of coverage-incomplete text skips.
        let mut buffer = [0; 8192];
        let n = file.read(&mut buffer).unwrap_or(0);
        if buffer[..n].contains(&0) {
            local_findings.push(crate::scanner::utils::create_skipped_finding(
                path,
                RULE_ID_BINARY_FILE,
                "Binary file detected (skipped)".to_string(),
                crate::model::Severity::Medium,
            ));
            return local_findings;
        }

        if oversized {
            let size = file_size.unwrap_or(0);
            local_findings.push(crate::scanner::utils::create_skipped_finding(
                path,
                RULE_ID_MAX_FILE_SIZE,
                format!(
                    "File size ({} bytes) exceeds limit ({} bytes)",
                    size, max_size
                ),
                crate::model::Severity::High,
            ));
            return local_findings;
        }

        // Reset cursor
        let _ = file.seek(SeekFrom::Start(0));

        let reader = BufReader::new(file);
        let mut context_buffer = VecDeque::with_capacity(5);

        for (line_idx, line) in reader.lines().enumerate() {
            // Early exit if limit reached globally
            if let Some(lim) = limit {
                if lim.check() {
                    break;
                }
            }

            match line {
                Ok(content) => {
                    let line_findings = scan_line(
                        &content,
                        line_idx + 1,
                        path,
                        rules,
                        config,
                        &context_buffer,
                        &score_params,
                    );

                    if !line_findings.is_empty() {
                        local_findings.extend(line_findings);
                    }

                    // Context buffer maintenance
                    if context_buffer.len() >= 5 {
                        context_buffer.pop_front();
                    }
                    context_buffer.push_back(content);
                }
                Err(err) => {
                    local_findings.clear();
                    local_findings.push(crate::scanner::utils::create_skipped_finding(
                        path,
                        RULE_ID_READ_ERROR,
                        format!("File could not be decoded as UTF-8 (skipped): {err}"),
                        crate::model::Severity::High,
                    ));
                    return local_findings;
                }
            }
        }
    } else if oversized {
        let size = file_size.unwrap_or(0);
        local_findings.push(crate::scanner::utils::create_skipped_finding(
            path,
            RULE_ID_MAX_FILE_SIZE,
            format!(
                "File size ({} bytes) exceeds limit ({} bytes)",
                size, max_size
            ),
            crate::model::Severity::High,
        ));
    } else {
        local_findings.push(crate::scanner::utils::create_skipped_finding(
            path,
            RULE_ID_READ_ERROR,
            "File could not be read (skipped)".to_string(),
            crate::model::Severity::High,
        ));
    }

    if local_findings.is_empty() {
        return local_findings;
    }

    // Update global limit counter and truncate if necessary
    if let Some(lim) = limit {
        if let Some(max) = lim.max {
            let count = local_findings.len();
            let prev = lim.counter.fetch_add(count, Ordering::Relaxed);

            if prev >= max {
                // Already over limit before we added
                return Vec::new();
            }

            let room = max.saturating_sub(prev);
            if count > room {
                local_findings.truncate(room);
            }
        } else {
            lim.counter
                .fetch_add(local_findings.len(), Ordering::Relaxed);
        }
    }

    local_findings
}

pub fn scan_content(content: &str, path: &Path, rules: &[Rule], config: &Config) -> Vec<Finding> {
    let mut findings = Vec::new();
    let mut context_buffer = VecDeque::with_capacity(5);
    let score_params = ScoreParams::default();

    for (line_idx, line) in content.lines().enumerate() {
        let line_findings = scan_line(
            line,
            line_idx + 1,
            path,
            rules,
            config,
            &context_buffer,
            &score_params,
        );
        findings.extend(line_findings);

        if context_buffer.len() >= 5 {
            context_buffer.pop_front();
        }
        context_buffer.push_back(line.to_string());
    }
    findings
}

/// A single directive at the start of an unquoted # or // line comment.
/// This conservative line lexer does not parse every source language.
fn inline_ignore(content: &str, rule_id: &str) -> bool {
    let mut quote = None;
    let mut escaped = false;
    let mut chars = content.char_indices().peekable();
    while let Some((offset, ch)) = chars.next() {
        if let Some(delimiter) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == delimiter {
                quote = None;
            }
            continue;
        }
        if matches!(ch, '\'' | '"' | '`') {
            quote = Some(ch);
            continue;
        }
        let comment_start = if ch == '#' {
            Some(offset + 1)
        } else if ch == '/' && chars.peek().is_some_and(|(_, next)| *next == '/') {
            Some(offset + 2)
        } else {
            None
        };
        if let Some(start) = comment_start {
            let token = content[start..].split_whitespace().next().unwrap_or("");
            return token == "veil:ignore" || token.strip_prefix("veil:ignore=") == Some(rule_id);
        }
    }
    false
}

fn scan_line(
    content: &str,
    line_number: usize,
    path: &Path,
    rules: &[Rule],
    config: &Config,
    context_buffer: &VecDeque<String>,
    score_params: &ScoreParams,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    // 1. Collect all matches
    let mut all_matches = Vec::new();
    let mut seen_matches = HashSet::new();
    let stripped = content
        .chars()
        .any(is_invisible_or_bidi)
        .then(|| StrippedText::new(content));
    let normalization_policy = NormalizationPolicy::default();
    let normalized = contains_jp_normalizable_char(content, normalization_policy)
        .then(|| normalize_jp_text(content, normalization_policy));

    for rule in rules {
        let rule_enabled = config
            .rules
            .get(&rule.id)
            .map(|r| r.enabled)
            .unwrap_or(rule.enabled);
        if !rule_enabled {
            continue;
        }

        if inline_ignore(content, &rule.id) {
            continue;
        }

        // Raw matching preserves existing custom-rule semantics.
        for mat in rule.pattern.find_iter(content) {
            let matched_str = mat.as_str();
            let span = FindingSpan {
                byte_start: mat.start(),
                byte_end: mat.end(),
            };
            if should_suppress_match(rule, content, span) {
                continue;
            }
            if let Some(validator) = rule.validator {
                if !validator(matched_str) {
                    continue;
                }
            }

            if seen_matches.insert((rule.id.clone(), span.byte_start, span.byte_end)) {
                all_matches.push(LineMatch { rule, span });
            }
        }

        // Stripped matching catches secrets obfuscated with zero-width or BiDi
        // control characters while mapping spans back to exact original offsets.
        if let Some(stripped) = &stripped {
            for mat in rule.pattern.find_iter(&stripped.stripped) {
                let matched_str = mat.as_str();
                let Some(span) = stripped.original_span(mat.start(), mat.end()) else {
                    continue;
                };
                if should_suppress_match(rule, content, span) {
                    continue;
                }
                if let Some(validator) = rule.validator {
                    if !validator(matched_str) {
                        continue;
                    }
                }

                if seen_matches.insert((rule.id.clone(), span.byte_start, span.byte_end)) {
                    all_matches.push(LineMatch { rule, span });
                }
            }
        }

        let Some(normalized) = &normalized else {
            continue;
        };
        if !uses_jp_normalization(rule) {
            continue;
        }

        // Normalized matching adds JP width/separator tolerance while still
        // returning original byte spans for masking and editor ranges.
        for mat in rule.pattern.find_iter(&normalized.normalized) {
            let matched_str = mat.as_str();
            let Some(span) = normalized.original_span(mat.start(), mat.end()) else {
                continue;
            };
            if should_suppress_match(rule, content, span) {
                continue;
            }
            if let Some(validator) = rule.validator {
                if !validator(matched_str) {
                    continue;
                }
            }

            if seen_matches.insert((rule.id.clone(), span.byte_start, span.byte_end)) {
                all_matches.push(LineMatch { rule, span });
            }
        }
    }

    if all_matches.is_empty() {
        return findings;
    }

    // 2. Generate Masked Snippet (Safe Output: Mask ALL secrets on the line)
    // Collect all ranges from all matches
    let ranges: Vec<_> = all_matches
        .iter()
        .map(|line_match| line_match.span.byte_start..line_match.span.byte_end)
        .collect();
    let placeholder = config.masking.placeholder.as_str();
    let masked_snippet = crate::masking::apply_masks(
        content,
        ranges,
        config.output.mask_mode.unwrap_or_default(),
        placeholder,
    );

    // 3. Create Findings
    for line_match in all_matches {
        let rule = line_match.rule;
        let matched_content =
            content[line_match.span.byte_start..line_match.span.byte_end].to_string();

        // Context Capture (Lookback only)
        let needed = rule.context_lines_before as usize;
        let available = context_buffer.len();
        let take = std::cmp::min(needed, available);
        let start = available - take;
        let context_before: Vec<String> = context_buffer.iter().skip(start).cloned().collect();
        let context_after = Vec::new();

        let mut finding = Finding {
            path: path.to_path_buf(),
            line_number,
            line_content: content.to_string(),
            rule_id: rule.id.clone(),
            matched_content,
            masked_snippet: masked_snippet.clone(), // Share the safe snippet
            severity: rule.severity.clone(),
            score: 0,
            grade: crate::rules::grade::Grade::Safe,
            span: line_match.span,
            utf16_range: utf16_range_for_span(line_number, content, line_match.span),
            context_before,
            context_after,
            commit_sha: None,
            author: None,
            date: None,
        };

        let final_score = calculate_score(rule, &finding, score_params);
        let grade = grade_from_score(final_score);

        finding.score = final_score;
        finding.grade = grade;

        findings.push(finding);
    }

    findings
}

struct LineMatch<'a> {
    rule: &'a Rule,
    span: FindingSpan,
}

fn is_invisible_or_bidi(c: char) -> bool {
    matches!(
        c as u32,
        0x200B..=0x200F | 0x202A..=0x202E | 0x2060 | 0x2066..=0x2069 | 0xFEFF
    )
}

struct StrippedText {
    stripped: String,
    /// `(stripped_byte_start, orig_byte_start, orig_byte_end)` per kept char.
    orig_char_spans: Vec<(usize, usize, usize)>,
}

impl StrippedText {
    fn new(content: &str) -> Self {
        let mut stripped = String::with_capacity(content.len());
        let mut orig_char_spans = Vec::with_capacity(content.len());
        for (orig_start, ch) in content.char_indices() {
            if is_invisible_or_bidi(ch) {
                continue;
            }
            let stripped_start = stripped.len();
            let orig_end = orig_start + ch.len_utf8();
            stripped.push(ch);
            orig_char_spans.push((stripped_start, orig_start, orig_end));
        }
        Self {
            stripped,
            orig_char_spans,
        }
    }

    fn original_span(&self, stripped_start: usize, stripped_end: usize) -> Option<FindingSpan> {
        if stripped_start >= stripped_end || stripped_end > self.stripped.len() {
            return None;
        }
        let first_idx = self
            .orig_char_spans
            .binary_search_by_key(&stripped_start, |&(s_start, _, _)| s_start)
            .ok()?;
        let end_idx = self
            .orig_char_spans
            .partition_point(|&(s_start, _, _)| s_start < stripped_end);
        if end_idx <= first_idx {
            return None;
        }
        let (_, byte_start, _) = self.orig_char_spans[first_idx];
        let (_, _, byte_end) = self.orig_char_spans[end_idx - 1];
        Some(FindingSpan {
            byte_start,
            byte_end,
        })
    }
}

fn utf16_range_for_span(line_number: usize, content: &str, span: FindingSpan) -> Range {
    let lsp_line = line_number.saturating_sub(1) as u32;
    Range {
        start: Position {
            line: lsp_line,
            character: utf16_units_before(content, span.byte_start),
        },
        end: Position {
            line: lsp_line,
            character: utf16_units_before(content, span.byte_end),
        },
    }
}

fn utf16_units_before(content: &str, byte_offset: usize) -> u32 {
    content[..byte_offset].encode_utf16().count() as u32
}

fn uses_jp_normalization(rule: &Rule) -> bool {
    rule.id.starts_with("pii.jp.")
        || rule.id.starts_with("jp.")
        || rule.category == "jp_pii"
        || rule.tags.iter().any(|tag| tag == "jp" || tag == "jp_pii")
}

pub fn should_suppress_match(rule: &Rule, content: &str, span: FindingSpan) -> bool {
    match rule.id.as_str() {
        "pii.person.name.keyword" => is_non_person_name_context(content, span),
        "pii.id.customer_member.keyword" => is_uid_accessor_context(content, span),
        "pii.jp.mynumber.unlabeled" => {
            let context = nearby_match_context(content, span, 24, 16);
            contains_any_literal(context, &["注文番号", "受付番号", "伝票番号"])
                || contains_any_ascii_case_insensitive(
                    context,
                    &["order", "order_id", "receipt", "ticket"],
                )
        }
        "pii.jp.postal_code" => has_adjacent_postal_version_marker(content, span),
        _ => false,
    }
}

// Scope exclusions to the current candidate, never a whole line or file.
fn is_non_person_name_context(content: &str, span: FindingSpan) -> bool {
    let (Some(before), Some(candidate)) = (
        content.get(..span.byte_start),
        content.get(span.byte_start..span.byte_end),
    ) else {
        return false;
    };
    // A lowercase port/name mapping phrase followed by a prose connective.
    // Inspect the whole remaining line: a greedy/truncated regex candidate can
    // otherwise swallow a later person label.
    if before.strip_suffix("port/").is_some_and(|prefix| {
        prefix
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '/'))
    }) && candidate
        .bytes()
        .all(|ch| ch.is_ascii_lowercase() || ch == b' ')
        && candidate.strip_prefix("name mapping ").is_some_and(|rest| {
            matches!(
                rest.split_whitespace().next(),
                Some("and" | "or" | "for" | "to" | "is")
            )
        })
        && !contains_person_name_label(&content[span.byte_start + "name mapping".len()..])
    {
        return true;
    }
    let candidate = candidate.to_ascii_lowercase();
    // A documentation compound noun, not a standalone person-name label.
    let compound_prefix = before.strip_suffix("container-").is_some_and(|prefix| {
        prefix
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '-'))
    });
    if compound_prefix
        && candidate.strip_prefix("name mapping").is_some_and(|rest| {
            rest.chars()
                .next()
                .is_none_or(|ch| !ch.is_ascii_alphanumeric() && ch != '_')
                // The regex may greedily include another labeled person in the
                // same candidate. Keep that candidate rather than hiding it.
                && !contains_person_name_label(rest)
        })
    {
        return true;
    }
    // These complete CI action labels are not personal names. Other YAML names,
    // including names on another part of the same line, remain candidates.
    before.trim() == "-"
        && candidate.strip_prefix("name:").is_some_and(|value| {
            let value = value.trim();
            let value =
                if let Some(quote) = value.chars().next().filter(|ch| matches!(ch, '\'' | '"')) {
                    // The name regex stops before the closing quote. Require
                    // the same quote in the original line before suppressing.
                    if !content[span.byte_end..].starts_with(quote)
                        || !ends_yaml_scalar(content, span.byte_end + quote.len_utf8())
                    {
                        return false;
                    }
                    value[quote.len_utf8()..].trim()
                } else {
                    if !ends_yaml_scalar(content, span.byte_end) {
                        return false;
                    }
                    value
                };
            matches!(value, "check formatting" | "run clippy")
        })
}

// Recognize only a Rust matches! tuple comparing optional UID references.
// A method call is code, not a labeled ID value. Anchoring the whole expression
// keeps strings, comments, literal IDs and additional ID labels out of this case.
fn is_uid_accessor_context(content: &str, span: FindingSpan) -> bool {
    use std::sync::LazyLock;
    static UID_COMPARISON: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(?x)
            ^ \s* (?: \|\| \s*)? matches! \( \(
                [a-zA-Z0-9_().|?&\x20]+ \.user_id\(\)\) \s*,
                \s* [a-z_][a-z0-9_]* \) \s*, \s*
                \(Some\([a-z_][a-z0-9_]*\), \s* Some\([a-z_][a-z0-9_]*\)\)
                \s* if \s* [a-z_][a-z0-9_]* \s* == \s* [a-z_][a-z0-9_]*
            \) \s*,? \s* $",
        )
        .expect("valid UID comparison context regex")
    });
    content
        .get(..span.byte_start)
        .is_some_and(|before| before.ends_with('.'))
        && content
            .get(span.byte_start..span.byte_end)
            .is_some_and(|candidate| candidate.starts_with("user_id()"))
        && UID_COMPARISON.is_match(content)
}

// The name regex may stop at punctuation inside a longer YAML scalar.
fn ends_yaml_scalar(content: &str, end: usize) -> bool {
    let after = &content[end..];
    after.trim().is_empty()
        || (after.trim_start().starts_with('#')
            && (after.starts_with(char::is_whitespace)
                || content[..end]
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)))
}

fn contains_person_name_label(content: &str) -> bool {
    content.contains("氏名")
        || content.contains("名前")
        || content
            .split(|ch: char| !ch.is_ascii_alphabetic() && ch != '_')
            .any(|token| token.eq_ignore_ascii_case("name"))
}

fn has_adjacent_postal_version_marker(content: &str, span: FindingSpan) -> bool {
    let Some(before_match) = content.get(..span.byte_start) else {
        return false;
    };
    let marker = trim_postal_marker_separator_suffix(before_match);

    marker.ends_with("バージョン")
        || ends_with_ascii_token_case_insensitive(
            marker,
            &["version", "build", "release", "rev", "commit"],
        )
}

fn trim_postal_marker_separator_suffix(mut content: &str) -> &str {
    while let Some(ch) = content.chars().next_back() {
        if ch.is_whitespace() || matches!(ch, ':' | '=' | '-' | '：' | '＝') {
            content = &content[..content.len() - ch.len_utf8()];
        } else {
            break;
        }
    }

    content
}

fn nearby_match_context(
    content: &str,
    span: FindingSpan,
    before_chars: usize,
    after_chars: usize,
) -> &str {
    let start = byte_index_before_chars(content, span.byte_start, before_chars);
    let end = byte_index_after_chars(content, span.byte_end, after_chars);
    &content[start..end]
}

fn byte_index_before_chars(content: &str, byte_end: usize, count: usize) -> usize {
    if count == 0 {
        return byte_end;
    }

    let mut seen = 0;
    for (index, _) in content[..byte_end].char_indices().rev() {
        seen += 1;
        if seen == count {
            return index;
        }
    }
    0
}

fn byte_index_after_chars(content: &str, byte_start: usize, count: usize) -> usize {
    if count == 0 {
        return byte_start;
    }

    let mut end = byte_start;
    for (seen, (index, ch)) in content[byte_start..].char_indices().enumerate() {
        if seen == count {
            break;
        }
        end = byte_start + index + ch.len_utf8();
    }
    end
}

fn contains_any_literal(content: &str, markers: &[&str]) -> bool {
    markers.iter().any(|marker| content.contains(marker))
}

fn contains_any_ascii_case_insensitive(content: &str, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|marker| contains_ascii_case_insensitive(content, marker))
}

fn contains_ascii_case_insensitive(content: &str, marker: &str) -> bool {
    let marker = marker.as_bytes();
    !marker.is_empty()
        && content
            .as_bytes()
            .windows(marker.len())
            .any(|window| window.eq_ignore_ascii_case(marker))
}

fn ends_with_ascii_token_case_insensitive(content: &str, markers: &[&str]) -> bool {
    markers
        .iter()
        .any(|marker| ends_with_ascii_token(content, marker))
}

fn ends_with_ascii_token(content: &str, marker: &str) -> bool {
    let marker = marker.as_bytes();
    if marker.is_empty() {
        return false;
    }

    let bytes = content.as_bytes();
    if bytes.len() < marker.len() {
        return false;
    }

    let start = bytes.len() - marker.len();
    bytes[start..].eq_ignore_ascii_case(marker)
        && is_ascii_token_boundary(
            start
                .checked_sub(1)
                .and_then(|index| bytes.get(index).copied()),
        )
}

fn is_ascii_token_boundary(byte: Option<u8>) -> bool {
    byte.is_none_or(|byte| !byte.is_ascii_alphanumeric() && byte != b'_')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FindingSpan, Severity};
    use regex::Regex;

    #[test]
    fn test_context_capture() {
        let rule = Rule {
            id: "test".to_string(),
            enabled: true,
            pattern: Regex::new("SECRET").unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 50,
            category: "test".to_string(),
            tags: vec![],
            base_score: None,
            context_lines_before: 2,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let rules = vec![rule];
        let config = Config::default();

        // line1
        // line2
        // line3
        // SECRET
        let content = "line1\nline2\nline3\nSECRET\nline5";
        let findings = scan_content(content, Path::new("test"), &rules, &config);

        assert_eq!(findings.len(), 1);
        let f = &findings[0];
        assert_eq!(f.line_number, 4);
        assert_eq!(f.context_before.len(), 2, "Should capture 2 context lines");
        assert_eq!(f.context_before[0], "line2");
        assert_eq!(f.context_before[1], "line3");
    }

    #[test]
    fn test_context_capture_start_of_file() {
        let rule = Rule {
            id: "test".to_string(),
            enabled: true,
            pattern: Regex::new("SECRET").unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 50,
            category: "test".to_string(),
            tags: vec![],
            base_score: None,
            context_lines_before: 2,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let rules = vec![rule];
        let config = Config::default();

        let content = "SECRET\nline2";
        let findings = scan_content(content, Path::new("test"), &rules, &config);

        assert_eq!(findings.len(), 1);
        let f = &findings[0];
        assert_eq!(f.line_number, 1);
        assert_eq!(f.context_before.len(), 0);
    }

    #[test]
    fn test_inline_ignore() {
        let rule = Rule {
            id: "test".to_string(),
            enabled: true,
            pattern: Regex::new("SECRET").unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 50,
            category: "test".to_string(),
            tags: vec![],
            base_score: None,
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let rules = vec![rule];
        let config = Config::default();

        // 1. Python style #
        let content = "SECRET # veil:ignore";
        let findings = scan_content(content, Path::new("test.py"), &rules, &config);
        assert!(findings.is_empty(), "Should ignore with #");

        // 2. Rust/JS style //
        let content = "SECRET // veil:ignore";
        let findings = scan_content(content, Path::new("test.rs"), &rules, &config);
        assert!(findings.is_empty(), "Should ignore with //");

        // 3. No ignore
        let content = "SECRET";
        let findings = scan_content(content, Path::new("test.rs"), &rules, &config);
        assert_eq!(findings.len(), 1, "Should find secret without ignore");

        // 4. Specific ignore (match)
        let content = "SECRET // veil:ignore=test";
        let findings = scan_content(content, Path::new("test.rs"), &rules, &config);
        assert!(
            findings.is_empty(),
            "Should ignore with matches specific ID"
        );

        // 5. Specific ignore (mismatch)
        let content = "SECRET // veil:ignore=other";
        let findings = scan_content(content, Path::new("test.rs"), &rules, &config);
        assert_eq!(findings.len(), 1, "Should NOT ignore if ID mismatch");
    }

    #[test]
    fn postal_code_suppression_requires_version_marker_token_boundaries() {
        let rule = Rule {
            id: "pii.jp.postal_code".to_string(),
            enabled: true,
            pattern: Regex::new(r"[0-9]{3}-[0-9]{4}").unwrap(),
            description: "test".to_string(),
            severity: Severity::Low,
            score: 40,
            category: "jp_pii".to_string(),
            tags: vec!["jp".to_string(), "postal_code".to_string()],
            base_score: Some(40),
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let span = |content: &str| {
            let byte_start = content.find("100-0001").unwrap();
            FindingSpan {
                byte_start,
                byte_end: byte_start + "100-0001".len(),
            }
        };

        let content = "building: 100-0001";
        assert!(!should_suppress_match(&rule, content, span(content)));
        let content = "preversion: 100-0001";
        assert!(!should_suppress_match(&rule, content, span(content)));
        let content = "version=2 address=100-0001";
        assert!(!should_suppress_match(&rule, content, span(content)));
        let content = "build: 100-0001";
        assert!(should_suppress_match(&rule, content, span(content)));
        let content = "version=100-0001";
        assert!(should_suppress_match(&rule, content, span(content)));
        let content = "バージョン: 100-0001";
        assert!(should_suppress_match(&rule, content, span(content)));
    }

    #[test]
    fn mynumber_unlabeled_suppression_is_scoped_to_candidate_context() {
        let rule = Rule {
            id: "pii.jp.mynumber.unlabeled".to_string(),
            enabled: true,
            pattern: Regex::new(r"[0-9]{4}-[0-9]{4}-[0-9]{4}").unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 90,
            category: "jp_pii".to_string(),
            tags: vec!["jp".to_string(), "mynumber".to_string()],
            base_score: Some(90),
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let rules = vec![rule];
        let config = Config::default();

        let findings = scan_content(
            r#"{"order_id":"A1","customer_id":"1234-5678-9012"}"#,
            Path::new("jp.json"),
            &rules,
            &config,
        );
        assert_eq!(findings.len(), 1);

        let suppressed = scan_content(
            r#"{"order_id":"1234-5678-9012"}"#,
            Path::new("jp.json"),
            &rules,
            &config,
        );
        assert!(suppressed.is_empty());
    }

    #[test]
    fn scan_content_detects_normalized_jp_pii_with_original_span() {
        let rule = Rule {
            id: "pii.jp.mynumber.keyword".to_string(),
            enabled: true,
            pattern: Regex::new(r"個人番号[^0-9]{0,24}[0-9]{4}[- ]?[0-9]{4}[- ]?[0-9]{4}").unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 92,
            category: "pii".to_string(),
            tags: vec!["jp".to_string(), "mynumber".to_string()],
            base_score: Some(92),
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: Some("jp_mynumber_len12".to_string()),
            validator: Some(crate::validators::jp::mynumber_len12),
            placeholder: None,
        };
        let rules = vec![rule];
        let config = Config::default();
        let content = "😀 個人番号：１２３４－５６７８－９０１８";

        let findings = scan_content(content, Path::new("jp.txt"), &rules, &config);

        assert_eq!(findings.len(), 1);
        let finding = &findings[0];
        let byte_start = content.find("個人番号").unwrap();
        let span = FindingSpan {
            byte_start,
            byte_end: content.len(),
        };
        assert_eq!(
            finding.matched_content,
            &content[span.byte_start..span.byte_end]
        );
        assert_eq!(finding.span, span);
        assert_eq!(finding.utf16_range.start.line, 0);
        assert_eq!(finding.utf16_range.start.character, 3);
        assert_eq!(
            finding.utf16_range.end.character,
            content.encode_utf16().count() as u32
        );
        assert!(!finding.masked_snippet.contains("１２３４"));
    }

    #[test]
    fn scan_content_requires_rule_opt_in_for_choonpu_separator() {
        let rule_without_choonpu = Rule {
            id: "pii.jp.mynumber.keyword".to_string(),
            enabled: true,
            pattern: Regex::new(
                r"(?:(?:基礎)?マイナンバー|個人番号|My\s*Number)[^0-9]{0,24}[0-9]{4}[- ]?[0-9]{4}[- ]?[0-9]{4}",
            )
            .unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 92,
            category: "pii".to_string(),
            tags: vec!["jp".to_string(), "mynumber".to_string()],
            base_score: Some(92),
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: Some("jp_mynumber_len12".to_string()),
            validator: Some(crate::validators::jp::mynumber_len12),
            placeholder: None,
        };
        let rules = vec![rule_without_choonpu];
        let config = Config::default();
        let content = "マイナンバー：１２３４－５６７８ー９０１８";

        let findings = scan_content(content, Path::new("jp.txt"), &rules, &config);

        assert!(findings.is_empty());

        let rule_with_choonpu = Rule {
            id: "pii.jp.mynumber.keyword".to_string(),
            enabled: true,
            pattern: Regex::new(
                r"(?:(?:基礎)?マイナンバー|個人番号|My\s*Number)[^0-9]{0,24}[0-9]{4}[- ー]?[0-9]{4}[- ー]?[0-9]{4}",
            )
            .unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 92,
            category: "pii".to_string(),
            tags: vec!["jp".to_string(), "mynumber".to_string()],
            base_score: Some(92),
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let rules = vec![rule_with_choonpu];

        let findings = scan_content(content, Path::new("jp.txt"), &rules, &config);

        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule_id, "pii.jp.mynumber.keyword");
        assert_eq!(findings[0].matched_content, content);
    }

    #[test]
    fn scan_content_does_not_apply_jp_normalization_to_secret_rules() {
        let rule = Rule {
            id: "creds.aws.access_key_id".to_string(),
            enabled: true,
            pattern: Regex::new(r"\b(AKIA|ASIA|AGPA|AIDA|AROA|AIPA|ANPA|ANVA)[0-9A-Z]{16}\b")
                .unwrap(),
            description: "test".to_string(),
            severity: Severity::High,
            score: 85,
            category: "secret".to_string(),
            tags: vec![
                "credential".to_string(),
                "cloud".to_string(),
                "aws".to_string(),
            ],
            base_score: Some(85),
            context_lines_before: 0,
            context_lines_after: 0,
            validator_id: None,
            validator: None,
            placeholder: None,
        };
        let rules = vec![rule];
        let config = Config::default();
        let content = "ＡＫＩＡ１２３４５６７８９０ＡＢＣＤＥＦ";

        let findings = scan_content(content, Path::new("secrets.txt"), &rules, &config);

        assert!(findings.is_empty());
    }

    #[test]
    fn scan_path_marks_max_file_size_skip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.txt");
        std::fs::write(&path, "SECRET\n").unwrap();
        let mut config = Config::default();
        config.core.max_file_size = Some(3);

        let result = scan_path(dir.path(), &[], &config);

        assert_eq!(result.skipped_files, 1);
        assert!(result.max_file_size_reached);
        assert!(!result.file_limit_reached);
    }

    #[test]
    fn scan_path_treats_oversized_binary_as_binary_skip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("large.bin");
        let mut data = vec![b'a'; 4096];
        data[2048] = 0;
        std::fs::write(&path, data).unwrap();
        let mut config = Config::default();
        config.core.max_file_size = Some(3);

        let result = scan_path(dir.path(), &[], &config);

        assert_eq!(result.skipped_files, 1);
        assert!(!result.max_file_size_reached);
        assert!(!result.file_limit_reached);
    }

    #[cfg(unix)]
    #[test]
    fn scan_path_marks_unreadable_file_as_incomplete() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret.txt");
        std::fs::write(&path, "SECRET\n").unwrap();
        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o000);
        std::fs::set_permissions(&path, permissions).unwrap();

        let result = scan_path(dir.path(), &[], &Config::default());

        let mut permissions = std::fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o644);
        std::fs::set_permissions(&path, permissions).unwrap();

        assert_eq!(result.skipped_files, 1);
        assert!(result.read_error_reached);
        assert!(!result.max_file_size_reached);
        assert!(!result.file_limit_reached);
    }

    #[test]
    fn scan_path_marks_line_decode_error_as_incomplete() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("latin1.txt");
        std::fs::write(&path, [b'a', 0xE9, b'\n']).unwrap();

        let result = scan_path(dir.path(), &[], &Config::default());

        assert_eq!(result.skipped_files, 1);
        assert!(result.read_error_reached);
        assert!(!result.max_file_size_reached);
        assert!(!result.file_limit_reached);
    }

    #[cfg(unix)]
    #[test]
    fn scan_path_marks_unreadable_directory_as_incomplete() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let blocked_dir = dir.path().join("blocked");
        std::fs::create_dir(&blocked_dir).unwrap();
        std::fs::write(blocked_dir.join("secret.txt"), "SECRET\n").unwrap();
        let mut permissions = std::fs::metadata(&blocked_dir).unwrap().permissions();
        permissions.set_mode(0o000);
        std::fs::set_permissions(&blocked_dir, permissions).unwrap();

        let result = scan_path(dir.path(), &[], &Config::default());

        let mut permissions = std::fs::metadata(&blocked_dir).unwrap().permissions();
        permissions.set_mode(0o755);
        std::fs::set_permissions(&blocked_dir, permissions).unwrap();

        assert_eq!(result.skipped_files, 1);
        assert!(result.read_error_reached);
        assert!(!result.max_file_size_reached);
        assert!(!result.file_limit_reached);
    }

    #[test]
    fn scan_content_detects_bidi_and_zero_width_obfuscated_secrets() {
        let rules = crate::get_default_rules();
        let config = Config::default();

        let aws_line = "AWS_ACCESS_KEY_ID=AK\u{200B}IA\u{202E}IOSF\u{200B}ODNN7EXAMPLE\n";
        let aws_findings = scan_content(aws_line, Path::new("bidi_aws.env"), &rules, &config);
        assert!(
            aws_findings
                .iter()
                .any(|f| f.rule_id == "creds.aws.access_key_id"),
            "expected creds.aws.access_key_id finding, got: {aws_findings:?}"
        );
        for f in &aws_findings {
            assert!(f.span.byte_start < f.span.byte_end);
            assert!(aws_line.is_char_boundary(f.span.byte_start));
            assert!(aws_line.is_char_boundary(f.span.byte_end));
            assert!(!f.masked_snippet.contains("ODNN7EXAMPLE"));
        }

        let gh_line = "GITHUB_TOKEN=ghp_\u{200B}1234567890abcdef\u{202E}1234567890abcdef1234\n";
        let gh_findings = scan_content(gh_line, Path::new("bidi_gh.env"), &rules, &config);
        assert!(
            !gh_findings.is_empty(),
            "expected GitHub PAT finding for BiDi-obfuscated token"
        );
        for f in &gh_findings {
            assert!(f.span.byte_start < f.span.byte_end);
            assert!(gh_line.is_char_boundary(f.span.byte_start));
            assert!(gh_line.is_char_boundary(f.span.byte_end));
            assert!(!f.masked_snippet.contains("1234567890abcdef"));
        }

        // Benign Rust code and benign Japanese text must remain FP=0.
        let benign =
            "fn main() {\n    let msg = \"こんにちは世界\";\n    println!(\"{msg}\");\n}\n";
        let benign_findings = scan_content(benign, Path::new("main.rs"), &rules, &config);
        assert!(
            benign_findings.is_empty(),
            "benign code triggered false positives: {benign_findings:?}"
        );
    }
}
