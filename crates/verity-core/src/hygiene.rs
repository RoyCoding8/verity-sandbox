use crate::verdict::{HygieneReport, HygieneViolation};
use std::collections::BTreeSet;

fn utf8_char_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else {
        4
    }
}

pub fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn starts_with_ident(bytes: &[u8], pos: usize, kw: &[u8]) -> bool {
    if pos > 0 && is_ident_byte(bytes[pos - 1]) {
        return false;
    }
    if bytes.get(pos..pos + kw.len()) != Some(kw) {
        return false;
    }
    bytes.get(pos + kw.len()).is_none_or(|&b| !is_ident_byte(b))
}

pub fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Checks whether `bytes[pos..]` starts a Rust raw string literal (`r"..."`,
/// `r#"..."#`, `br#"..."#`, `cr#"..."#`) and returns `(content_start, hash_count)`.
pub fn match_rust_raw_string_start(bytes: &[u8], pos: usize) -> Option<(usize, usize)> {
    if pos > 0 && is_ident_byte(bytes[pos - 1]) {
        return None;
    }
    let mut i = pos;
    if matches!(bytes.get(i), Some(b'b' | b'c')) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let mut hashes = 0usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) == Some(&b'"') {
        Some((i + 1, hashes))
    } else {
        None
    }
}

/// Returns the byte index immediately after a closed raw string literal whose
/// content starts at `content_start` with `hashes` `#` delimiters, or `None`
/// if the raw string literal is unclosed.
pub fn find_rust_raw_string_end(
    bytes: &[u8],
    content_start: usize,
    hashes: usize,
) -> Option<usize> {
    let mut i = content_start;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    None
}

/// Returns the byte index immediately after a normal `"..."` Rust string literal
/// starting at `pos` (where `bytes[pos] == b'"'`).
pub fn find_rust_string_end(bytes: &[u8], pos: usize) -> usize {
    let mut i = pos + 1;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'\\' {
            i = (i + 2).min(len);
        } else if bytes[i] == b'"' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    len
}

/// Checks whether `bytes[pos..]` starts a Rust char literal (as opposed to a
/// lifetime like `'a` or `'static`) and returns the byte index right after the
/// closing `'`.
pub fn match_rust_char_literal(bytes: &[u8], pos: usize) -> Option<usize> {
    if bytes.get(pos) != Some(&b'\'') {
        return None;
    }
    let next = *bytes.get(pos + 1)?;
    if next == b'\'' || next == b'\n' || next == b'\r' {
        return None;
    }
    if next == b'\\' {
        let escaped = *bytes.get(pos + 2)?;
        if escaped == b'\n' || escaped == b'\r' {
            return None;
        }
        if bytes.get(pos + 3) == Some(&b'\'') {
            return Some(pos + 4);
        }
        let mut i = pos + 3;
        let limit = (pos + 14).min(bytes.len());
        while i < limit {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            if bytes[i] == b'\n' || bytes[i] == b'\r' {
                return None;
            }
            i += 1;
        }
        return None;
    }
    let after_ch = pos + 1 + utf8_char_width(next);
    if bytes.get(after_ch) == Some(&b'\'') {
        Some(after_ch + 1)
    } else {
        None
    }
}

/// Parses a Rust string literal (`"..."` or `r#"..."#`) at `pos` and returns
/// `(unescaped_value, next_index)`. Returns `None` if unclosed or not a string literal.
pub fn parse_rust_string_literal(source: &str, pos: usize) -> Option<(String, usize)> {
    let bytes = source.as_bytes();
    if let Some((content_start, hashes)) = match_rust_raw_string_start(bytes, pos) {
        let end = find_rust_raw_string_end(bytes, content_start, hashes)?;
        let content_end = end - (1 + hashes);
        return Some((source[content_start..content_end].to_string(), end));
    }

    if bytes.get(pos) != Some(&b'"') {
        return None;
    }
    let mut i = pos + 1;
    let len = bytes.len();
    let mut out = String::with_capacity(len.saturating_sub(i));
    while i < len {
        if bytes[i] == b'\\' {
            i += 1;
            if i >= len {
                return None;
            }
            match bytes[i] {
                b'n' => {
                    out.push('\n');
                    i += 1;
                }
                b'r' => {
                    out.push('\r');
                    i += 1;
                }
                b't' => {
                    out.push('\t');
                    i += 1;
                }
                b'\\' => {
                    out.push('\\');
                    i += 1;
                }
                b'"' => {
                    out.push('"');
                    i += 1;
                }
                b'\'' => {
                    out.push('\'');
                    i += 1;
                }
                b if b < 0x80 => {
                    out.push(b as char);
                    i += 1;
                }
                _ => {
                    let ch = source[i..].chars().next()?;
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        } else if bytes[i] == b'"' {
            return Some((out, i + 1));
        } else if bytes[i] < 0x80 {
            out.push(bytes[i] as char);
            i += 1;
        } else {
            let ch = source[i..].chars().next()?;
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    None
}

#[derive(Clone, Copy)]
enum RustScanState {
    Code,
    LineComment,
    BlockComment(usize),
    StringLit,
    RawStringLit(usize),
}

/// Strips Rust line comments (`//`) and nested block comments (`/* ... */`),
/// and when `strip_literals` is true also replaces string and char literals
/// with whitespace while preserving 1-to-1 line numbering.
pub fn strip_rust_source(source: &str, strip_literals: bool) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len + 2);
    let mut state = RustScanState::Code;

    while i < len {
        match state {
            RustScanState::LineComment => {
                if bytes[i] == b'\n' {
                    out.push('\n');
                    state = RustScanState::Code;
                }
                i += 1;
            }
            RustScanState::BlockComment(depth) => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    state = RustScanState::BlockComment(depth + 1);
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    if depth == 1 {
                        out.push(' ');
                        state = RustScanState::Code;
                    } else {
                        state = RustScanState::BlockComment(depth - 1);
                    }
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            RustScanState::StringLit => {
                if bytes[i] == b'\\' {
                    if !strip_literals {
                        out.push('\\');
                    }
                    i += 1;
                    if i < len {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                            i += 1;
                        } else if !strip_literals && bytes[i] < 0x80 {
                            out.push(bytes[i] as char);
                            i += 1;
                        } else if !strip_literals {
                            let ch = source[i..].chars().next().unwrap();
                            out.push(ch);
                            i += ch.len_utf8();
                        } else {
                            i += 1;
                        }
                    }
                } else if bytes[i] == b'"' {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push('"');
                    }
                    state = RustScanState::Code;
                    i += 1;
                } else if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else if strip_literals {
                    i += 1;
                } else if bytes[i] < 0x80 {
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    let ch = source[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            RustScanState::RawStringLit(hashes) => {
                if bytes[i] == b'"' {
                    let mut matched = 0usize;
                    while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                        matched += 1;
                    }
                    if matched == hashes {
                        if strip_literals {
                            out.push(' ');
                        } else {
                            out.push_str(&source[i..i + 1 + hashes]);
                        }
                        state = RustScanState::Code;
                        i += 1 + hashes;
                        continue;
                    }
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else if strip_literals {
                    i += 1;
                } else if bytes[i] < 0x80 {
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    let ch = source[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
            RustScanState::Code => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    out.push(' ');
                    state = RustScanState::LineComment;
                    i += 2;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    out.push(' ');
                    state = RustScanState::BlockComment(1);
                    i += 2;
                } else if let Some((content_start, hashes)) = match_rust_raw_string_start(bytes, i)
                {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push_str(&source[i..content_start]);
                    }
                    state = RustScanState::RawStringLit(hashes);
                    i = content_start;
                } else if bytes[i] == b'"' {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push('"');
                    }
                    state = RustScanState::StringLit;
                    i += 1;
                } else if let Some(after_char) = match_rust_char_literal(bytes, i) {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push_str(&source[i..after_char]);
                    }
                    i = after_char;
                } else if bytes[i] < 0x80 {
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    let ch = source[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }

    out
}

fn split_lines_nonempty(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let len = bytes.len();
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'\n' {
            let end = if i > start && bytes[i - 1] == b'\r' {
                i - 1
            } else {
                i
            };
            lines.push(text[start..end].to_string());
            start = i + 1;
        }
        i += 1;
    }
    if start < len || lines.is_empty() {
        let end = if len > start && bytes[len - 1] == b'\r' {
            len - 1
        } else {
            len
        };
        lines.push(text[start..end].to_string());
    }
    lines
}

/// Strips Rust comments, string literals, and char literals while preserving
/// 1-to-1 line numbering.
pub fn scan_rust_lines(source: &str) -> Vec<String> {
    let stripped = strip_rust_source(source, true);
    split_lines_nonempty(&stripped)
}

/// Tokenizes comment- and literal-stripped Rust source into zero-allocation
/// `(&str, 1-based line)` pairs in a single flat pass. Preserves `r#use`,
/// `r#as`, and `r#self` so raw identifiers do not spoof Rust keywords and
/// corrupt import state, while normalizing other `r#<ident>` tokens to `<ident>`.
fn flush_rust_word<'a>(
    stripped: &'a str,
    tokens: &mut Vec<(&'a str, usize)>,
    word_start: &mut Option<usize>,
    end: usize,
    line_no: usize,
) {
    if let Some(start) = word_start.take() {
        let slice = &stripped[start..end];
        let token = if let Some(ident) = slice.strip_prefix("r#") {
            if matches!(ident, "use" | "as" | "self") {
                slice
            } else {
                ident
            }
        } else {
            slice
        };
        tokens.push((token, line_no));
    }
}

pub fn rust_tokens_from_stripped(stripped: &str) -> Vec<(&str, usize)> {
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut tokens = Vec::with_capacity(len + 1);
    let mut line_no = 1usize;
    let mut i = 0usize;
    let mut word_start: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        if b == b'\n' {
            flush_rust_word(stripped, &mut tokens, &mut word_start, i, line_no);
            line_no += 1;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            flush_rust_word(stripped, &mut tokens, &mut word_start, i, line_no);
            i += 1;
            continue;
        }
        if word_start.is_none()
            && b == b'r'
            && i + 2 < len
            && bytes[i + 1] == b'#'
            && is_ident_byte(bytes[i + 2])
        {
            word_start = Some(i);
            i += 3;
            continue;
        }
        if is_ident_byte(b) {
            if word_start.is_none() {
                word_start = Some(i);
            }
            i += 1;
            continue;
        }
        if b < 0x80 {
            flush_rust_word(stripped, &mut tokens, &mut word_start, i, line_no);
            tokens.push((&stripped[i..i + 1], line_no));
            i += 1;
            continue;
        }
        let w = utf8_char_width(b).min(len - i);
        if word_start.is_none() {
            word_start = Some(i);
        }
        i += w;
    }
    flush_rust_word(stripped, &mut tokens, &mut word_start, len, line_no);
    tokens
}

/// Extracts literal file paths referenced by `include!("...")` (including raw
/// string literals and `core::include!` / `std::include!`) in Rust source.
pub fn extract_rust_include_paths(source: &str) -> Vec<String> {
    let stripped = strip_rust_source(source, false);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paths = Vec::new();

    while i < len {
        if let Some((content_start, hashes)) = match_rust_raw_string_start(bytes, i) {
            i = find_rust_raw_string_end(bytes, content_start, hashes).unwrap_or(len);
            continue;
        }
        if bytes[i] == b'"' {
            i = find_rust_string_end(bytes, i);
            continue;
        }
        if let Some(after_char) = match_rust_char_literal(bytes, i) {
            i = after_char;
            continue;
        }
        if starts_with_ident(bytes, i, b"include") {
            let mut j = skip_ws(bytes, i + 7);
            if bytes.get(j) == Some(&b'!') {
                j = skip_ws(bytes, j + 1);
                if matches!(bytes.get(j), Some(b'(' | b'[' | b'{')) {
                    j = skip_ws(bytes, j + 1);
                    if let Some((path, next_i)) = parse_rust_string_literal(&stripped, j) {
                        paths.push(path);
                        i = next_i;
                        continue;
                    }
                }
            }
        }
        i += utf8_char_width(bytes[i]).min(len - i);
    }

    paths
}

fn kani_namespaces<'a>(tokens: &[(&'a str, usize)]) -> BTreeSet<&'a str> {
    let mut namespaces = BTreeSet::from(["kani"]);
    loop {
        let previous = namespaces.len();
        for triple in tokens.windows(3) {
            if namespaces.contains(triple[0].0) && triple[1].0 == "as" {
                namespaces.insert(triple[2].0);
            }
        }
        for statement in tokens.split(|(token, _)| *token == ";") {
            if statement.iter().any(|(token, _)| *token == "use")
                && statement
                    .iter()
                    .any(|(token, _)| namespaces.contains(*token))
            {
                for triple in statement.windows(3) {
                    if triple[0].0 == "self" && triple[1].0 == "as" {
                        namespaces.insert(triple[2].0);
                    }
                }
            }
        }
        if namespaces.len() == previous {
            break;
        }
    }
    namespaces
}

fn kani_assumption_lines(tokens: &[(&str, usize)]) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let namespaces = kani_namespaces(tokens);
    let mut aliases = BTreeSet::new();
    let mut imports = BTreeSet::new();
    for statement in tokens.split(|(token, _)| *token == ";") {
        let Some(start) = statement.iter().position(|(token, _)| *token == "use") else {
            continue;
        };
        let import = &statement[start + 1..];
        if !import.iter().any(|(token, _)| namespaces.contains(*token)) {
            continue;
        }
        if import
            .iter()
            .any(|(token, _)| *token == "assume" || *token == "*")
        {
            imports.insert(statement[start].1);
            aliases.insert("assume");
            for triple in import.windows(3) {
                if triple[0].0 == "assume" && triple[1].0 == "as" {
                    aliases.insert(triple[2].0);
                }
            }
        }
    }
    let mut lines = BTreeSet::new();
    let mut in_import = false;
    for (index, (token, line)) in tokens.iter().enumerate() {
        if *token == "use" {
            in_import = true;
        }
        if *token == ";" {
            in_import = false;
        }
        let qualified = *token == "assume"
            && index >= 3
            && tokens[index - 1].0 == ":"
            && tokens[index - 2].0 == ":"
            && namespaces.contains(tokens[index - 3].0);
        if (qualified || aliases.contains(*token)) && !in_import {
            lines.insert(*line);
        }
    }
    (lines, imports)
}

pub fn hygiene_lint_rust(rel_path: &str, source: &str) -> HygieneReport {
    let mut violations = Vec::new();
    let stripped = strip_rust_source(source, true);
    let scanned_lines = split_lines_nonempty(&stripped);
    let tokens = rust_tokens_from_stripped(&stripped);
    let namespaces = kani_namespaces(&tokens);
    let (assumption_lines, assumption_imports) = kani_assumption_lines(&tokens);
    let attribute_lines = |attribute: &str| -> BTreeSet<usize> {
        tokens
            .windows(4)
            .filter(|part| {
                namespaces.contains(part[0].0)
                    && part[1].0 == ":"
                    && part[2].0 == ":"
                    && part[3].0 == attribute
            })
            .map(|part| part[0].1)
            .chain(
                tokens
                    .split(|(token, _)| *token == ";")
                    .filter_map(|statement| {
                        let start = statement.iter().position(|(token, _)| *token == "use")?;
                        let import = &statement[start + 1..];
                        (import.iter().any(|(token, _)| namespaces.contains(*token))
                            && import.iter().any(|(token, _)| *token == attribute))
                        .then_some(statement[start].1)
                    }),
            )
            .collect()
    };
    let stub_lines = attribute_lines("stub");
    let panic_lines = attribute_lines("should_panic");
    for (idx, code) in scanned_lines.into_iter().enumerate() {
        let line_no = idx + 1;
        if assumption_imports.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "no-kani-assume-import".into(),
                path: rel_path.into(),
                line: line_no,
                detail: "Kani assumption imports/reexports are unsupported; use fully qualified calls in main-owned artifacts".into(),
            });
        }
        if stub_lines.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "no-kani-stub".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "kani::stub mocks out real implementation logic".to_string(),
            });
        }
        if panic_lines.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "no-should-panic".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "kani::should_panic weakens proof obligations".to_string(),
            });
        }
        if code.contains("no-unwinding-assertions") {
            violations.push(HygieneViolation {
                rule: "require-unwinding-assertions".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "disabling unwinding assertions allows vacuous loop bounds".to_string(),
            });
        }
        if assumption_lines.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "unreviewed-kani-assume".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail:
                    "kani::assume requires a frozen main-owned assumption; comments cannot authorize it"
                        .to_string(),
            });
        }
    }
    HygieneReport { violations }
}

#[derive(Default)]
struct VerusScanState<'a> {
    prev3: &'a str,
    prev2: &'a str,
    prev1: &'a str,
    verifier_paren_depth: usize,
}

impl<'a> VerusScanState<'a> {
    fn check_token(
        &mut self,
        token: &'a str,
        line: usize,
        rel_path: &str,
        violations: &mut Vec<HygieneViolation>,
    ) {
        if self.verifier_paren_depth == 0 {
            if token == "(" && self.prev1 == "verifier" {
                self.verifier_paren_depth = 1;
            }
        } else if token == "(" {
            self.verifier_paren_depth += 1;
        } else if token == ")" {
            self.verifier_paren_depth -= 1;
        }

        let external = token.len() == 8
            && token == "external"
            && (self.verifier_paren_depth > 0
                || (self.prev3 == "verifier" && self.prev2 == ":" && self.prev1 == ":"));
        let banned = match token.len() {
            5 => token == "admit",
            6 => token == "assume",
            13 => token == "external_body" || token == "uninterpreted",
            20 => token == "assume_specification",
            25 => token == "external_fn_specification",
            27 => token == "external_type_specification",
            28 => token == "external_trait_specification",
            _ => false,
        };
        if external || banned {
            violations.push(HygieneViolation {
                rule: "no-verus-admission".into(),
                path: rel_path.into(),
                line,
                detail: "Verus admissions and external specifications are unsupported".into(),
            });
        }
        self.prev3 = self.prev2;
        self.prev2 = self.prev1;
        self.prev1 = token;
    }
}

pub fn hygiene_lint_verus(rel_path: &str, source: &str) -> HygieneReport {
    let stripped = strip_rust_source(source, true);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut violations = Vec::new();
    let mut state = VerusScanState::default();
    let mut line_no = 1usize;
    let mut word_start: Option<usize> = None;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b == b'\n' || b.is_ascii_whitespace() {
            if let Some(start) = word_start.take() {
                let slice = &stripped[start..i];
                let token = match slice.strip_prefix("r#") {
                    Some(ident) if !matches!(ident, "use" | "as" | "self") => ident,
                    _ => slice,
                };
                state.check_token(token, line_no, rel_path, &mut violations);
            }
            if b == b'\n' {
                line_no += 1;
            }
            i += 1;
            continue;
        }
        if word_start.is_none()
            && b == b'r'
            && i + 2 < len
            && bytes[i + 1] == b'#'
            && is_ident_byte(bytes[i + 2])
        {
            word_start = Some(i);
            i += 3;
            continue;
        }
        if is_ident_byte(b) {
            if word_start.is_none() {
                word_start = Some(i);
            }
            i += 1;
            continue;
        }
        if b < 0x80 {
            if let Some(start) = word_start.take() {
                let slice = &stripped[start..i];
                let token = match slice.strip_prefix("r#") {
                    Some(ident) if !matches!(ident, "use" | "as" | "self") => ident,
                    _ => slice,
                };
                state.check_token(token, line_no, rel_path, &mut violations);
            }
            state.check_token(&stripped[i..i + 1], line_no, rel_path, &mut violations);
            i += 1;
            continue;
        }
        let w = utf8_char_width(b).min(len - i);
        if word_start.is_none() {
            word_start = Some(i);
        }
        i += w;
    }
    if let Some(start) = word_start.take() {
        let slice = &stripped[start..len];
        let token = match slice.strip_prefix("r#") {
            Some(ident) if !matches!(ident, "use" | "as" | "self") => ident,
            _ => slice,
        };
        state.check_token(token, line_no, rel_path, &mut violations);
    }
    HygieneReport { violations }
}

/// Checks whether `bytes[pos..]` starts a Lean 4 `Char` literal (`'c'`, `'\n'`,
/// `'"'`, `'\''`, `'\xNN'`, `'\uNNNN'`) without misclassifying identifier primes
/// like `x'`.
fn match_lean_char_literal(bytes: &[u8], pos: usize) -> Option<usize> {
    if bytes.get(pos) != Some(&b'\'') {
        return None;
    }
    if pos > 0 && (is_ident_byte(bytes[pos - 1]) || bytes[pos - 1] == b'\'') {
        return None;
    }
    let next = *bytes.get(pos + 1)?;
    if next == b'\'' || next == b'\n' || next == b'\r' {
        return None;
    }
    if next == b'\\' {
        let escaped = *bytes.get(pos + 2)?;
        if escaped == b'\n' || escaped == b'\r' {
            return None;
        }
        if bytes.get(pos + 3) == Some(&b'\'') {
            return Some(pos + 4);
        }
        let mut i = pos + 3;
        let limit = (pos + 10).min(bytes.len());
        while i < limit {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            if bytes[i] == b'\n' || bytes[i] == b'\r' {
                return None;
            }
            i += 1;
        }
        return None;
    }
    let after_ch = pos + 1 + utf8_char_width(next);
    if bytes.get(after_ch) == Some(&b'\'') {
        Some(after_ch + 1)
    } else {
        None
    }
}

#[derive(Clone, Copy)]
enum LeanScanState {
    Code,
    LineComment,
    BlockComment(usize),
    StringLit,
}

/// Strips Lean 4 line comments (`--`), nested block comments (`/- ... -/`),
/// char literals (`'...'`), and string literals (`"..."`) while preserving
/// line breaks.
fn strip_lean_source(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len + 2);
    let mut state = LeanScanState::Code;

    while i < len {
        match state {
            LeanScanState::LineComment => {
                if bytes[i] == b'\n' {
                    out.push('\n');
                    state = LeanScanState::Code;
                }
                i += 1;
            }
            LeanScanState::BlockComment(depth) => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'-') {
                    state = LeanScanState::BlockComment(depth + 1);
                    i += 2;
                } else if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'/') {
                    if depth == 1 {
                        out.push(' ');
                        state = LeanScanState::Code;
                    } else {
                        state = LeanScanState::BlockComment(depth - 1);
                    }
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            LeanScanState::StringLit => {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < len {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                } else if bytes[i] == b'"' {
                    out.push(' ');
                    state = LeanScanState::Code;
                    i += 1;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            LeanScanState::Code => {
                if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
                    out.push(' ');
                    state = LeanScanState::LineComment;
                    i += 2;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'-') {
                    out.push(' ');
                    state = LeanScanState::BlockComment(1);
                    i += 2;
                } else if let Some(after_char) = match_lean_char_literal(bytes, i) {
                    out.push(' ');
                    i = after_char;
                } else if bytes[i] == b'"' {
                    out.push(' ');
                    state = LeanScanState::StringLit;
                    i += 1;
                } else if bytes[i] < 0x80 {
                    out.push(bytes[i] as char);
                    i += 1;
                } else {
                    let ch = source[i..].chars().next().unwrap();
                    out.push(ch);
                    i += ch.len_utf8();
                }
            }
        }
    }

    out
}

/// Strips Lean 4 line comments (`--`), nested block comments (`/- ... -/`),
/// char literals (`'...'`), and string literals (`"..."`) while preserving
/// 1-to-1 line numbering.
pub fn scan_lean_lines(source: &str) -> Vec<String> {
    let stripped = strip_lean_source(source);
    split_lines_nonempty(&stripped)
}

fn check_lean_banned_token(token: &str) -> Option<(&'static str, &'static str)> {
    match token {
        "sorry" => Some(("no-sorry", "proof contains sorry")),
        "sorryAx" => Some(("no-sorry", "proof references sorryAx")),
        "admit" => Some(("no-sorry", "proof contains admit")),
        "axiom" => Some(("no-custom-axiom", "custom axiom weakens logical soundness")),
        "partial" => Some(("no-partial", "partial allows compiled runtime divergence")),
        "unsafe" => Some(("no-unsafe", "unsafe bypasses the Lean kernel")),
        "implemented_by" => Some((
            "no-implemented-by",
            "implemented_by diverges from proved definition",
        )),
        "extern" => Some(("no-extern", "extern diverges from proved definition")),
        "csimp" => Some(("no-csimp", "csimp rewrites compiled code outside kernel")),
        "native_decide" => Some(("no-native-decide", "native_decide trusts the compiler")),
        _ => None,
    }
}

/// Layer 1 Lean 4 escape-hatch lint. Blocks sorry, custom axioms, and
/// compiler-divergence constructs (`partial`, `unsafe`, `@[implemented_by]`,
/// `@[extern]`, `@[csimp]`, `native_decide`) using a comment-, char-, and
/// string-aware scanner.
pub fn hygiene_lint_lean(rel_path: &str, source: &str) -> HygieneReport {
    let mut violations = Vec::new();
    let stripped = strip_lean_source(source);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut line_no = 1usize;
    let mut tok_start: Option<usize> = None;
    let mut i = 0usize;

    let flush = |violations: &mut Vec<HygieneViolation>,
                 tok_start: &mut Option<usize>,
                 end: usize,
                 line_no: usize| {
        if let Some(start) = tok_start.take() {
            if let Some((rule, detail)) = check_lean_banned_token(&stripped[start..end]) {
                violations.push(HygieneViolation {
                    rule: rule.to_string(),
                    path: rel_path.to_string(),
                    line: line_no,
                    detail: detail.to_string(),
                });
            }
        }
    };

    while i < len {
        let b = bytes[i];
        if b < 0x80 {
            if is_ident_byte(b) || b == b'\'' {
                if tok_start.is_none() {
                    tok_start = Some(i);
                }
            } else {
                flush(&mut violations, &mut tok_start, i, line_no);
                if b == b'\n' {
                    line_no += 1;
                }
            }
            i += 1;
        } else {
            let w = utf8_char_width(b).min(len - i);
            if tok_start.is_none() {
                tok_start = Some(i);
            }
            i += w;
        }
    }
    flush(&mut violations, &mut tok_start, len, line_no);
    HygieneReport { violations }
}

pub fn validate_lean_elaboration_boundary(source: &str) -> Result<(), String> {
    let code = strip_lean_source(source);
    let tokens: Vec<_> = code
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '\'')
        .filter(|token| !token.is_empty())
        .collect();
    for token in &tokens {
        if [
            "macro",
            "macro_rules",
            "syntax",
            "declare_syntax_cat",
            "elab",
            "elab_rules",
            "notation",
            "infix",
            "infixl",
            "infixr",
            "prefix",
            "postfix",
            "mixfix",
            "initialize",
            "builtin_initialize",
            "run_cmd",
            "run_elab",
            "run_meta",
            "run_tac",
            "deriving",
            "attribute",
            "export",
        ]
        .contains(token)
        {
            return Err(format!(
                "unavailable: Lean candidate elaborator/syntax hooks are unsupported ({token})"
            ));
        }
    }
    let mut characters = code.chars().filter(|ch| !ch.is_whitespace()).peekable();
    while let Some(character) = characters.next() {
        if character == '#' || (character == '@' && characters.peek() == Some(&'[')) {
            return Err("unavailable: Lean candidate elaborator/syntax hooks are unsupported (command or attribute)".into());
        }
    }
    Ok(())
}

/// Strips TLA+ line comments (`\* ...`), nested block comments (`(* ... *)`),
/// and string literals (`"..."`) while preserving line breaks.
pub fn tla_code(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut code = String::with_capacity(len + 1);
    let mut depth = 0usize;
    let mut string = false;
    let mut line_comment = false;

    while i < len {
        let b = bytes[i];
        if line_comment {
            if b == b'\n' {
                code.push('\n');
                line_comment = false;
            }
            i += 1;
            continue;
        }
        let next = bytes.get(i + 1).copied();
        if depth == 0 && !string && b == b'\\' && next == Some(b'*') {
            line_comment = true;
            i += 2;
        } else if !string && b == b'(' && next == Some(b'*') {
            depth += 1;
            code.push(' ');
            i += 2;
        } else if depth > 0 && b == b'*' && next == Some(b')') {
            depth -= 1;
            i += 2;
        } else if depth > 0 {
            if b == b'\n' {
                code.push('\n');
            }
            i += 1;
        } else if string && b == b'\\' {
            i = (i + 2).min(len);
        } else if b == b'"' {
            string = !string;
            code.push(' ');
            i += 1;
        } else if !string {
            if b < 0x80 {
                code.push(b as char);
                i += 1;
            } else {
                let ch = source[i..].chars().next().unwrap();
                code.push(ch);
                i += ch.len_utf8();
            }
        } else {
            i += 1;
        }
    }
    code
}

/// Layer 1 TLA+/TLC assumption lint. Blocks `ASSUME`, `ASSUMPTION`, and `AXIOM`
/// outside comments and string literals.
pub fn hygiene_lint_tlc(rel_path: &str, source: &str) -> HygieneReport {
    let mut violations = Vec::new();
    let stripped = tla_code(source);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut line_no = 1usize;
    let mut tok_start: Option<usize> = None;
    let mut i = 0usize;

    let flush = |violations: &mut Vec<HygieneViolation>,
                 tok_start: &mut Option<usize>,
                 end: usize,
                 line_no: usize| {
        if let Some(start) = tok_start.take() {
            let token = &stripped[start..end];
            if matches!(token, "ASSUME" | "ASSUMPTION" | "AXIOM") {
                violations.push(HygieneViolation {
                    rule: "no-tlc-assumption".to_string(),
                    path: rel_path.to_string(),
                    line: line_no,
                    detail: "TLC module assumption requires a separately qualified policy"
                        .to_string(),
                });
            }
        }
    };

    while i < len {
        let b = bytes[i];
        if b < 0x80 {
            if is_ident_byte(b) {
                if tok_start.is_none() {
                    tok_start = Some(i);
                }
            } else {
                flush(&mut violations, &mut tok_start, i, line_no);
                if b == b'\n' {
                    line_no += 1;
                }
            }
            i += 1;
        } else {
            let w = utf8_char_width(b).min(len - i);
            if tok_start.is_none() {
                tok_start = Some(i);
            }
            i += w;
        }
    }
    flush(&mut violations, &mut tok_start, len, line_no);
    HygieneReport { violations }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unclosed_raw_string_with_multibyte_utf8_returns_none_without_panicking() {
        assert_eq!(parse_rust_string_literal("r#\"hello界", 0), None);
        assert_eq!(parse_rust_string_literal("r###\"界", 0), None);
        assert_eq!(
            parse_rust_string_literal("r#\"hello界\"#", 0),
            Some(("hello界".to_string(), 13))
        );
    }

    #[test]
    fn raw_use_identifier_does_not_corrupt_in_import_state() {
        let src = "fn harness() { let _ = (r#use, kani::assume(false)); }\n";
        let report = hygiene_lint_rust("proof.rs", src);
        assert!(!report.is_clean(), "expected violation for kani::assume");
        assert!(report
            .violations
            .iter()
            .any(|v| v.rule == "unreviewed-kani-assume"));
    }

    #[test]
    fn verus_hygiene_catches_parenthesized_external_and_type_trait_specs() {
        for source in [
            "verus! { #[verifier(external)] fn f() {} }",
            "verus! { #[verifier(inline, external)] fn f() {} }",
            "verus! { #[verifier::external_type_specification] struct ExT(T); }",
            "verus! { #[verifier(external_type_specification)] struct ExT(T); }",
            "verus! { #[verifier::external_trait_specification] trait ExTr {} }",
            "verus! { #[verifier(external_trait_specification)] trait ExTr {} }",
        ] {
            assert!(
                !hygiene_lint_verus("proof.rs", source).is_clean(),
                "{source}"
            );
        }
        assert!(hygiene_lint_verus("proof.rs", "fn external() {}\n").is_clean());
    }

    #[test]
    fn lean_char_literal_quote_does_not_swallow_following_sorry() {
        let src = "def q : Char := '\"'\ntheorem bad : False := sorry\ndef q2 : Char := '\"'\n";
        let report = hygiene_lint_lean("Spec.lean", src);
        assert!(!report.is_clean());
        assert_eq!(report.violations[0].rule, "no-sorry");
        assert_eq!(report.violations[0].line, 2);

        let escaped =
            "def a : Char := '\\''\ndef b : Char := '\\n'\ntheorem bad : False := sorry\n";
        let report = hygiene_lint_lean("Spec.lean", escaped);
        assert!(!report.is_clean());
        assert_eq!(report.violations[0].line, 3);
    }

    #[test]
    fn tlc_hygiene_blocks_assume_assumption_and_axiom() {
        for kw in ["ASSUME", "ASSUMPTION", "AXIOM"] {
            let src = format!("---- MODULE M ----\n{kw} TRUE\n====\n");
            assert!(!hygiene_lint_tlc("M.tla", &src).is_clean(), "{kw}");
        }
        let clean =
            "---- MODULE M ----\n\\* ASSUME AXIOM\n(* ASSUMPTION *)\nS == \"AXIOM\"\n====\n";
        assert!(hygiene_lint_tlc("M.tla", clean).is_clean());
    }

    #[test]
    fn extract_rust_include_paths_finds_includes_and_ignores_comments_and_strings() {
        let src = r##"
// include!("commented.inc")
const S: &str = "include!(\"string.inc\")";
include!("payload.inc");
std::include!(r#"nested/other.inc"#);
"##;
        assert_eq!(
            extract_rust_include_paths(src),
            vec!["payload.inc".to_string(), "nested/other.inc".to_string()]
        );
    }
}
