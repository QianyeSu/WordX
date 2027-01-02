use wordx_span::{escape_xml_attr, escape_xml_text};

use crate::OmmlError;

const CTRL_PR: &str = r#"<m:ctrlPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr></m:ctrlPr>"#;
const R_FONTS: &str = r#"<w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr>"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MathRunStyle {
    Italic,
    Plain,
    NormalText,
    Bold,
    BoldItalic,
    SansSerif,
    Fraktur,
    Monospace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NaryLimLoc {
    UndOvr,
    SubSup,
}

#[derive(Debug, Clone)]
struct PreScriptExpr {
    sub: Expr,
    sup: Expr,
    base: Expr,
}

#[derive(Debug, Clone)]
struct DelimExpr {
    beg: String,
    sep: Option<String>,
    end: String,
    parts: Vec<Expr>,
}

#[derive(Debug, Clone)]
struct GroupChrExpr {
    chr: &'static str,
    pos: &'static str,
    inner: Expr,
}

#[derive(Debug, Clone)]
struct NaryExpr {
    chr: &'static str,
    lim_loc: NaryLimLoc,
    sub: Option<Expr>,
    sup: Option<Expr>,
    body: Expr,
}

#[derive(Debug, Clone)]
struct MatrixExpr {
    rows: Vec<Vec<Expr>>,
    default_align: &'static str,
    col_aligns: Vec<&'static str>,
}

#[derive(Debug, Clone)]
enum Expr {
    Seq(Vec<Expr>),
    Run {
        text: String,
        style: MathRunStyle,
    },
    Frac {
        num: Box<Expr>,
        den: Box<Expr>,
        no_bar: bool,
    },
    Sup {
        base: Box<Expr>,
        sup: Box<Expr>,
    },
    Sub {
        base: Box<Expr>,
        sub: Box<Expr>,
    },
    SubSup {
        base: Box<Expr>,
        sub: Box<Expr>,
        sup: Box<Expr>,
    },
    PreScript(Box<PreScriptExpr>),
    Delim(Box<DelimExpr>),
    BorderBox {
        inner: Box<Expr>,
    },
    Bar {
        pos: &'static str,
        inner: Box<Expr>,
    },
    Acc {
        chr: &'static str,
        inner: Box<Expr>,
    },
    Rad {
        deg: Option<Box<Expr>>,
        inner: Box<Expr>,
    },
    GroupChr(Box<GroupChrExpr>),
    Nary(Box<NaryExpr>),
    LimLow {
        base: Box<Expr>,
        lim: Box<Expr>,
    },
    LimUpp {
        base: Box<Expr>,
        lim: Box<Expr>,
    },
    Matrix(Box<MatrixExpr>),
    EqArr {
        lines: Vec<Expr>,
    },
    Aln,
}

fn starts_with_command(s: &str, cmd: &str) -> bool {
    let Some(after_slash) = s.strip_prefix('\\') else {
        return false;
    };
    let Some(rest) = after_slash.strip_prefix(cmd) else {
        return false;
    };
    !rest.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}

fn is_nary_stop_command(s: &str) -> bool {
    for cmd in [
        "right",
        "middle",
        "end",
        "approx",
        "equiv",
        "neq",
        "ne",
        "leq",
        "le",
        "geq",
        "ge",
        "sim",
        "propto",
        "to",
        "rightarrow",
        "leftarrow",
        "leftrightarrow",
        "Rightarrow",
        "iff",
        "implies",
        "in",
        "notin",
        "subset",
        "subseteq",
    ] {
        if starts_with_command(s, cmd) {
            return true;
        }
    }
    false
}

/// Maximum recursion / nesting depth enforced across LaTeX math compilation and OMML extraction.
pub const MAX_OMML_DEPTH: usize = 128;

type LimitsAndScripts = (Option<bool>, Option<Expr>, Option<Expr>);

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
    active_style: Option<MathRunStyle>,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
            active_style: None,
        }
    }

    #[inline]
    fn enter_depth(&mut self) -> Result<(), OmmlError> {
        self.depth += 1;
        if self.depth > MAX_OMML_DEPTH {
            self.depth -= 1;
            return Err(OmmlError::NestingLimitExceeded);
        }
        Ok(())
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c.is_whitespace() {
                self.bump();
            } else {
                break;
            }
        }
    }

    fn parse_seq(&mut self, stop_on_rbrace: bool, stop_on_right: bool) -> Result<Expr, OmmlError> {
        let counted = stop_on_rbrace || stop_on_right;
        if counted {
            self.enter_depth()?;
        }
        let res = self.parse_seq_inner(stop_on_rbrace, stop_on_right);
        if counted {
            self.depth -= 1;
        }
        res
    }

    fn parse_seq_inner(
        &mut self,
        stop_on_rbrace: bool,
        stop_on_right: bool,
    ) -> Result<Expr, OmmlError> {
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.rest().is_empty() {
                if stop_on_rbrace {
                    return Err(OmmlError::UnclosedBrace);
                }
                if stop_on_right {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                break;
            }
            if stop_on_rbrace && self.peek() == Some('}') {
                self.bump();
                break;
            }
            if stop_on_right
                && (starts_with_command(self.rest(), "right")
                    || starts_with_command(self.rest(), "middle"))
            {
                break;
            }
            items.push(self.parse_scripted()?);
        }
        Ok(collapse_seq(items))
    }

    #[inline(never)]
    fn parse_seq_until_bracket(&mut self) -> Result<Expr, OmmlError> {
        self.enter_depth()?;
        let res = self.parse_seq_until_bracket_inner();
        self.depth -= 1;
        res
    }

    fn parse_seq_until_bracket_inner(&mut self) -> Result<Expr, OmmlError> {
        let mut items = Vec::new();
        let mut bracket_depth = 0usize;
        loop {
            self.skip_ws();
            if self.rest().is_empty() {
                return Err(OmmlError::UnclosedDelimiter);
            }
            match self.peek() {
                Some(']') if bracket_depth == 0 => {
                    self.bump();
                    break;
                }
                Some('[') => {
                    bracket_depth += 1;
                    items.push(self.parse_scripted()?);
                }
                Some(']') => {
                    bracket_depth = bracket_depth.saturating_sub(1);
                    items.push(self.parse_scripted()?);
                }
                _ => items.push(self.parse_scripted()?),
            }
        }
        Ok(collapse_seq(items))
    }

    #[inline(never)]
    fn parse_nary_body(&mut self) -> Result<Expr, OmmlError> {
        self.enter_depth()?;
        let res = self.parse_nary_body_inner();
        self.depth -= 1;
        res
    }

    fn parse_nary_body_inner(&mut self) -> Result<Expr, OmmlError> {
        let mut items = Vec::new();
        let mut paren_depth = 0usize;
        let mut bracket_depth = 0usize;
        loop {
            self.skip_ws();
            let r = self.rest();
            if r.is_empty() {
                break;
            }
            if paren_depth == 0 && bracket_depth == 0 {
                match self.peek() {
                    Some('}') | Some('&') | Some(',') | Some(';') | Some(')') | Some(']') => break,
                    Some('+') | Some('-') | Some('=') | Some('<') | Some('>') => {
                        if !items.is_empty() {
                            break;
                        }
                    }
                    Some('\\') if r.starts_with(r"\\") || is_nary_stop_command(r) => break,
                    _ => {}
                }
            }
            match self.peek() {
                Some('(') => paren_depth += 1,
                Some(')') => paren_depth = paren_depth.saturating_sub(1),
                Some('[') => bracket_depth += 1,
                Some(']') => bracket_depth = bracket_depth.saturating_sub(1),
                _ => {}
            }
            let item = self.parse_scripted()?;
            if !matches!(&item, Expr::Seq(v) if v.is_empty()) {
                items.push(item);
            }
        }
        Ok(collapse_seq(items))
    }

    #[inline(never)]
    fn parse_matrix_rows(&mut self, env_name: &str) -> Result<Vec<Vec<Expr>>, OmmlError> {
        self.enter_depth()?;
        let res = self.parse_matrix_rows_inner(env_name);
        self.depth -= 1;
        res
    }

    fn parse_matrix_rows_inner(&mut self, env_name: &str) -> Result<Vec<Vec<Expr>>, OmmlError> {
        let mut rows: Vec<Vec<Expr>> = Vec::new();
        let mut cur_row: Vec<Expr> = Vec::new();
        let mut cur_cell: Vec<Expr> = Vec::new();

        loop {
            self.skip_ws();
            let r = self.rest();
            if r.is_empty() {
                return Err(OmmlError::UnclosedDelimiter);
            }
            if starts_with_command(r, "end") {
                self.pos += r"\end".len();
                let end_name = self.read_brace_text()?;
                if end_name.trim() != env_name {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                if !cur_cell.is_empty() || !cur_row.is_empty() {
                    cur_row.push(collapse_seq(cur_cell));
                    rows.push(cur_row);
                }
                break;
            }
            if self.peek() == Some('&') {
                self.bump();
                cur_row.push(collapse_seq(std::mem::take(&mut cur_cell)));
                continue;
            }
            if r.starts_with(r"\\") {
                self.pos += 2;
                // Skip optional row spacing like \\[2pt]
                self.skip_ws();
                if self.peek() == Some('[') {
                    self.bump();
                    while let Some(c) = self.bump() {
                        if c == ']' {
                            break;
                        }
                    }
                }
                cur_row.push(collapse_seq(std::mem::take(&mut cur_cell)));
                rows.push(std::mem::take(&mut cur_row));
                continue;
            }
            cur_cell.push(self.parse_scripted()?);
        }

        if rows.is_empty() {
            rows.push(vec![Expr::Seq(Vec::new())]);
        }
        let max_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        for row in &mut rows {
            while row.len() < max_cols {
                row.push(Expr::Seq(Vec::new()));
            }
        }
        Ok(rows)
    }

    #[inline(never)]
    fn parse_aligned_lines(&mut self, env_name: &str) -> Result<Vec<Expr>, OmmlError> {
        self.enter_depth()?;
        let res = self.parse_aligned_lines_inner(env_name);
        self.depth -= 1;
        res
    }

    fn parse_aligned_lines_inner(&mut self, env_name: &str) -> Result<Vec<Expr>, OmmlError> {
        let mut lines: Vec<Expr> = Vec::new();
        let mut cur_line: Vec<Expr> = Vec::new();

        loop {
            self.skip_ws();
            let r = self.rest();
            if r.is_empty() {
                return Err(OmmlError::UnclosedDelimiter);
            }
            if starts_with_command(r, "end") {
                self.pos += r"\end".len();
                let end_name = self.read_brace_text()?;
                if end_name.trim() != env_name {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                if !cur_line.is_empty() {
                    lines.push(collapse_seq(cur_line));
                }
                break;
            }
            if self.peek() == Some('&') {
                self.bump();
                cur_line.push(Expr::Aln);
                continue;
            }
            if r.starts_with(r"\\") {
                self.pos += 2;
                self.skip_ws();
                if self.peek() == Some('[') {
                    self.bump();
                    while let Some(c) = self.bump() {
                        if c == ']' {
                            break;
                        }
                    }
                }
                lines.push(collapse_seq(std::mem::take(&mut cur_line)));
                continue;
            }
            cur_line.push(self.parse_scripted()?);
        }

        if lines.is_empty() {
            lines.push(Expr::Seq(Vec::new()));
        }
        Ok(lines)
    }

    fn consume_primes(&mut self, first: char) -> String {
        self.bump();
        let mut primes = String::from(first);
        let is_ascii = first == '\'';
        while let Some(c) = self.peek() {
            let matches_group = if is_ascii {
                c == '\''
            } else {
                is_unicode_prime(c)
            };
            if matches_group {
                self.bump();
                primes.push(c);
            } else {
                break;
            }
        }
        primes
    }

    fn parse_scripted(&mut self) -> Result<Expr, OmmlError> {
        let mut base = self.parse_atom()?;

        let mut limits_override: Option<bool> = None;
        let mut sub: Option<Expr> = None;
        let mut sup: Option<Expr> = None;
        let mut extra_depth = 0usize;

        let res = (|| -> Result<Expr, OmmlError> {
            loop {
                self.skip_ws();
                if starts_with_command(self.rest(), "limits") {
                    self.pos += r"\limits".len();
                    limits_override = Some(true);
                    continue;
                }
                if starts_with_command(self.rest(), "nolimits") {
                    self.pos += r"\nolimits".len();
                    limits_override = Some(false);
                    continue;
                }
                match self.peek() {
                    Some(c) if is_prime_char(c) && !is_prime_expr(&base) => {
                        if sup.is_some() {
                            self.enter_depth()?;
                            extra_depth += 1;
                            base = finalize_script(
                                base,
                                limits_override.take(),
                                sub.take(),
                                sup.take(),
                            );
                        }
                        let primes = self.consume_primes(c);
                        sup = Some(Expr::Run {
                            text: primes,
                            style: self.active_style.unwrap_or(MathRunStyle::Plain),
                        });
                    }
                    Some('_') => {
                        if sub.is_some() {
                            self.enter_depth()?;
                            extra_depth += 1;
                            base = finalize_script(
                                base,
                                limits_override.take(),
                                sub.take(),
                                sup.take(),
                            );
                        }
                        self.bump();
                        sub = Some(self.parse_script_arg()?);
                    }
                    Some('^') => {
                        if sup.is_some() {
                            self.enter_depth()?;
                            extra_depth += 1;
                            base = finalize_script(
                                base,
                                limits_override.take(),
                                sub.take(),
                                sup.take(),
                            );
                        }
                        self.bump();
                        sup = Some(self.parse_script_arg()?);
                    }
                    _ => break,
                }
            }

            Ok(finalize_script(base, limits_override, sub, sup))
        })();

        self.depth -= extra_depth;
        res
    }

    fn parse_script_arg(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        if self.peek() == Some('{') {
            self.bump();
            self.parse_seq(true, false)
        } else {
            self.enter_depth()?;
            let res = self.parse_atom();
            self.depth -= 1;
            res
        }
    }

    fn parse_group(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        if self.peek() != Some('{') {
            self.enter_depth()?;
            let res = self.parse_atom();
            self.depth -= 1;
            return res;
        }
        self.bump();
        self.parse_seq(true, false)
    }

    fn read_brace_text(&mut self) -> Result<String, OmmlError> {
        self.skip_ws();
        if self.peek() != Some('{') {
            return match self.bump() {
                Some(c) => Ok(c.to_string()),
                None => Err(OmmlError::UnexpectedEnd),
            };
        }
        self.bump(); // consume '{'
        let mut depth = 1usize;
        if self.depth + depth > MAX_OMML_DEPTH {
            return Err(OmmlError::NestingLimitExceeded);
        }
        let mut out = String::new();
        while let Some(c) = self.bump() {
            match c {
                '{' => {
                    depth += 1;
                    if self.depth + depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    out.push(c);
                }
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(out);
                    }
                    out.push(c);
                }
                '\\' => {
                    if let Some(esc) = self.bump() {
                        out.push(esc);
                    } else {
                        return Err(OmmlError::UnclosedBrace);
                    }
                }
                other => out.push(other),
            }
        }
        Err(OmmlError::UnclosedBrace)
    }

    fn parse_atom(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        match self.peek() {
            Some('{') => {
                self.bump();
                self.parse_seq(true, false)
            }
            Some('\\') => self.parse_command(),
            Some(ch) => {
                self.bump();
                let mapped = if ch == '-' { '−' } else { ch };
                let default_style = if mapped.is_ascii_digit()
                    || is_prime_char(mapped)
                    || matches!(
                        mapped,
                        '+' | '−' | '=' | ',' | '.' | '(' | ')' | '[' | ']' | '|' | '…' | '∘'
                    ) {
                    MathRunStyle::Plain
                } else {
                    MathRunStyle::Italic
                };
                Ok(Expr::Run {
                    text: mapped.to_string(),
                    style: self.active_style.unwrap_or(default_style),
                })
            }
            None => Err(OmmlError::UnexpectedEnd),
        }
    }

    #[inline(never)]
    fn parse_escaped_cmd(&mut self) -> Result<Expr, OmmlError> {
        let escaped = self.bump().ok_or(OmmlError::UnexpectedEnd)?;
        let text = match escaped {
            ',' | ':' | ';' | ' ' => " ".to_string(),
            '!' => String::new(),
            '|' => "‖".to_string(),
            other => other.to_string(),
        };
        Ok(Expr::Run {
            text,
            style: self.active_style.unwrap_or(MathRunStyle::Plain),
        })
    }

    #[inline(never)]
    fn parse_nary_cmd(
        &mut self,
        chr: &'static str,
        default_lim_loc: NaryLimLoc,
    ) -> Result<Expr, OmmlError> {
        let (limits_override, sub, sup) = self.parse_optional_limits_and_sub_sup()?;
        let lim_loc = match limits_override {
            Some(true) => NaryLimLoc::UndOvr,
            Some(false) => NaryLimLoc::SubSup,
            None => default_lim_loc,
        };
        let body = self.parse_nary_body()?;
        Ok(Expr::Nary(Box::new(NaryExpr {
            chr,
            lim_loc,
            sub,
            sup,
            body,
        })))
    }

    #[inline(never)]
    fn parse_limit_op_cmd(&mut self, op_text: &str) -> Result<Expr, OmmlError> {
        let (limits_override, sub, sup) = self.parse_optional_limits_and_sub_sup()?;
        let base = Expr::Run {
            text: op_text.to_string(),
            style: self.active_style.unwrap_or(MathRunStyle::Plain),
        };
        let use_limits = limits_override.unwrap_or(true);
        Ok(if use_limits {
            wrap_lim_low_upp(base, sub, sup)
        } else {
            wrap_sub_sup(base, sub, sup)
        })
    }

    #[inline(never)]
    fn parse_frac_cmd(&mut self) -> Result<Expr, OmmlError> {
        let num = self.parse_group()?;
        let den = self.parse_group()?;
        Ok(Expr::Frac {
            num: Box::new(num),
            den: Box::new(den),
            no_bar: false,
        })
    }

    #[inline(never)]
    fn parse_binom_cmd(&mut self) -> Result<Expr, OmmlError> {
        let num = self.parse_group()?;
        let den = self.parse_group()?;
        Ok(Expr::Delim(Box::new(DelimExpr {
            beg: "(".to_string(),
            sep: None,
            end: ")".to_string(),
            parts: vec![Expr::Frac {
                num: Box::new(num),
                den: Box::new(den),
                no_bar: true,
            }],
        })))
    }

    #[inline(never)]
    fn parse_over_under_brace(
        &mut self,
        chr: &'static str,
        pos: &'static str,
    ) -> Result<Expr, OmmlError> {
        let inner = self.parse_group()?;
        let (_, sub, sup) = self.parse_optional_limits_and_sub_sup()?;
        let grp = Expr::GroupChr(Box::new(GroupChrExpr { chr, pos, inner }));
        Ok(wrap_lim_low_upp(grp, sub, sup))
    }

    #[inline(never)]
    fn parse_xarrow_cmd(&mut self, cmd: &str) -> Result<Expr, OmmlError> {
        self.skip_ws();
        let sub = if self.peek() == Some('[') {
            self.bump();
            Some(self.parse_seq_until_bracket()?)
        } else {
            None
        };
        let sup_raw = self.parse_group()?;
        let sup = if is_empty_expr(&sup_raw) {
            None
        } else {
            Some(sup_raw)
        };
        let arrow = Expr::Run {
            text: if cmd == "xrightarrow" {
                "→".to_string()
            } else {
                "←".to_string()
            },
            style: self.active_style.unwrap_or(MathRunStyle::Plain),
        };
        Ok(wrap_lim_low_upp(arrow, sub, sup))
    }

    #[inline(never)]
    fn parse_sqrt_cmd(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        let deg = if self.peek() == Some('[') {
            self.bump();
            Some(Box::new(self.parse_seq_until_bracket()?))
        } else {
            None
        };
        let inner = self.parse_group()?;
        Ok(Expr::Rad {
            deg,
            inner: Box::new(inner),
        })
    }

    #[inline(never)]
    fn parse_left_cmd(&mut self) -> Result<Expr, OmmlError> {
        let beg = self.read_delim()?;
        let mut parts = vec![self.parse_seq(false, true)?];
        let mut sep: Option<String> = None;

        while starts_with_command(self.rest(), "middle") {
            self.pos += r"\middle".len();
            let mid = self.read_delim()?;
            let next_part = self.parse_seq(false, true)?;
            match &sep {
                None => {
                    sep = Some(mid);
                    parts.push(next_part);
                }
                Some(existing) if existing == &mid => {
                    parts.push(next_part);
                }
                Some(_) => {
                    if let Some(last) = parts.last_mut() {
                        let extra = Expr::Run {
                            text: mid,
                            style: self.active_style.unwrap_or(MathRunStyle::Plain),
                        };
                        let merged = collapse_seq(vec![
                            std::mem::replace(last, Expr::Seq(Vec::new())),
                            extra,
                            next_part,
                        ]);
                        *last = merged;
                    } else {
                        parts.push(next_part);
                    }
                }
            }
        }

        if !starts_with_command(self.rest(), "right") {
            return Err(OmmlError::UnclosedDelimiter);
        }
        self.pos += r"\right".len();
        let end = self.read_delim()?;
        Ok(Expr::Delim(Box::new(DelimExpr {
            beg,
            sep,
            end,
            parts,
        })))
    }

    #[inline(never)]
    fn parse_substack_lines(&mut self) -> Result<Vec<Expr>, OmmlError> {
        self.enter_depth()?;
        let res = self.parse_substack_lines_inner();
        self.depth -= 1;
        res
    }

    fn parse_substack_lines_inner(&mut self) -> Result<Vec<Expr>, OmmlError> {
        self.skip_ws();
        if self.peek() != Some('{') {
            return Ok(vec![self.parse_group()?]);
        }
        self.bump(); // consume '{'
        let mut lines: Vec<Expr> = Vec::new();
        let mut cur_line: Vec<Expr> = Vec::new();

        loop {
            self.skip_ws();
            let r = self.rest();
            if r.is_empty() {
                return Err(OmmlError::UnclosedBrace);
            }
            if self.peek() == Some('}') {
                self.bump();
                lines.push(collapse_seq(cur_line));
                break;
            }
            if r.starts_with(r"\\") {
                self.pos += 2;
                self.skip_ws();
                if self.peek() == Some('[') {
                    self.bump();
                    while let Some(c) = self.bump() {
                        if c == ']' {
                            break;
                        }
                    }
                }
                lines.push(collapse_seq(std::mem::take(&mut cur_line)));
                continue;
            }
            cur_line.push(self.parse_scripted()?);
        }

        Ok(lines)
    }

    #[inline(never)]
    fn parse_substack_cmd(&mut self) -> Result<Expr, OmmlError> {
        let mut lines = self.parse_substack_lines()?;
        if lines.is_empty() {
            return Ok(Expr::Seq(Vec::new()));
        }
        if lines.len() == 1 {
            return Ok(lines.pop().unwrap_or_else(|| Expr::Seq(Vec::new())));
        }
        if lines.len() == 2 {
            let mut it = lines.into_iter();
            if let (Some(num), Some(den)) = (it.next(), it.next()) {
                return Ok(Expr::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    no_bar: true,
                });
            }
            return Ok(Expr::Seq(Vec::new()));
        }
        Ok(Expr::Matrix(Box::new(MatrixExpr {
            rows: lines.into_iter().map(|line| vec![line]).collect(),
            default_align: "center",
            col_aligns: Vec::new(),
        })))
    }

    #[inline(never)]
    fn parse_begin_cmd(&mut self) -> Result<Expr, OmmlError> {
        let env_raw = self.read_brace_text()?;
        let env = env_raw.trim();
        match env {
            "aligned" | "align*" | "align" | "split" | "gather" | "gather*" | "gathered" => {
                let lines = self.parse_aligned_lines(env)?;
                return Ok(Expr::EqArr { lines });
            }
            "array" => {
                let spec = self.read_brace_text()?;
                let col_aligns = parse_array_col_spec(&spec);
                let rows = self.parse_matrix_rows(env)?;
                return Ok(Expr::Matrix(Box::new(MatrixExpr {
                    rows,
                    default_align: "center",
                    col_aligns,
                })));
            }
            _ => {}
        }
        let (delim, left_align) = match env {
            "matrix" | "smallmatrix" => (None, false),
            "pmatrix" => (Some(("(".to_string(), ")".to_string())), false),
            "bmatrix" => (Some(("[".to_string(), "]".to_string())), false),
            "Bmatrix" => (Some(("{".to_string(), "}".to_string())), false),
            "vmatrix" => (Some(("|".to_string(), "|".to_string())), false),
            "Vmatrix" => (Some(("‖".to_string(), "‖".to_string())), false),
            "cases" => (Some(("{".to_string(), String::new())), true),
            other => return Err(OmmlError::UnsupportedCommand(format!("begin{{{other}}}"))),
        };
        let rows = self.parse_matrix_rows(env)?;
        let mat = Expr::Matrix(Box::new(MatrixExpr {
            rows,
            default_align: if left_align { "left" } else { "center" },
            col_aligns: Vec::new(),
        }));
        Ok(match delim {
            Some((beg, end)) => Expr::Delim(Box::new(DelimExpr {
                beg,
                sep: None,
                end,
                parts: vec![mat],
            })),
            None => mat,
        })
    }

    #[inline(never)]
    fn parse_text_cmd(&mut self, style: MathRunStyle) -> Result<Expr, OmmlError> {
        let txt = self.read_brace_text()?;
        Ok(Expr::Run { text: txt, style })
    }

    #[inline(never)]
    fn parse_styled_group(&mut self, style: MathRunStyle) -> Result<Expr, OmmlError> {
        let prev = self.active_style;
        self.active_style = Some(style);
        let res = self.parse_group()?;
        self.active_style = prev;
        // Keep single-token styled groups (e.g. `\mathrm{h}`) wrapped in `Expr::Seq`
        // so `emit_seq_into` does not coalesce them into adjacent bare `Plain` runs
        // such as digits, operators, or delimiters outside the group.
        Ok(match res {
            Expr::Seq(_) => res,
            other => Expr::Seq(vec![other]),
        })
    }

    #[inline(never)]
    fn parse_bmod_cmd(&self) -> Expr {
        Expr::Seq(vec![Expr::Run {
            text: " mod ".to_string(),
            style: self.active_style.unwrap_or(MathRunStyle::Plain),
        }])
    }

    #[inline(never)]
    fn parse_operatorname_cmd(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        let mut use_limits = if self.peek() == Some('*') {
            self.bump();
            true
        } else {
            false
        };
        let base = self.parse_styled_group(MathRunStyle::Plain)?;
        let (limits_override, sub, sup) = self.parse_optional_limits_and_sub_sup()?;
        if let Some(lim) = limits_override {
            use_limits = lim;
        }
        if sub.is_none() && sup.is_none() {
            return Ok(base);
        }
        Ok(if use_limits {
            wrap_lim_low_upp(base, sub, sup)
        } else {
            wrap_sub_sup(base, sub, sup)
        })
    }

    #[inline(never)]
    fn parse_boxed_cmd(&mut self) -> Result<Expr, OmmlError> {
        Ok(Expr::BorderBox {
            inner: Box::new(self.parse_group()?),
        })
    }

    #[inline(never)]
    fn parse_prescript_cmd(&mut self) -> Result<Expr, OmmlError> {
        let sup = self.parse_group()?;
        let sub = self.parse_group()?;
        let base = self.parse_group()?;
        Ok(Expr::PreScript(Box::new(PreScriptExpr { sub, sup, base })))
    }

    #[inline(never)]
    fn parse_bar_cmd(&mut self, pos: &'static str) -> Result<Expr, OmmlError> {
        Ok(Expr::Bar {
            pos,
            inner: Box::new(self.parse_group()?),
        })
    }

    #[inline(never)]
    fn parse_acc_cmd(&mut self, chr: &'static str) -> Result<Expr, OmmlError> {
        Ok(Expr::Acc {
            chr,
            inner: Box::new(self.parse_group()?),
        })
    }

    #[inline(never)]
    fn parse_lim_cmd(&mut self, upper: bool) -> Result<Expr, OmmlError> {
        let lim = self.parse_group()?;
        let base = self.parse_group()?;
        Ok(if upper {
            Expr::LimUpp {
                base: Box::new(base),
                lim: Box::new(lim),
            }
        } else {
            Expr::LimLow {
                base: Box::new(base),
                lim: Box::new(lim),
            }
        })
    }

    #[inline(never)]
    fn parse_mapped_font_cmd(
        &mut self,
        mapper: fn(&str) -> String,
        style: MathRunStyle,
    ) -> Result<Expr, OmmlError> {
        let txt = self.read_brace_text()?;
        Ok(Expr::Run {
            text: mapper(&txt),
            style,
        })
    }

    #[inline(never)]
    fn parse_symbol_cmd(&self, cmd: &str) -> Result<Expr, OmmlError> {
        let (sym, upright) =
            map_symbol(cmd).ok_or_else(|| OmmlError::UnsupportedCommand(cmd.to_string()))?;
        let default_style = if upright {
            MathRunStyle::Plain
        } else {
            MathRunStyle::Italic
        };
        Ok(Expr::Run {
            text: sym.to_string(),
            style: self.active_style.unwrap_or(default_style),
        })
    }

    fn parse_command(&mut self) -> Result<Expr, OmmlError> {
        self.bump(); // consume '\'
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_alphabetic() {
                self.bump();
            } else {
                break;
            }
        }
        let cmd = &self.src[start..self.pos];
        if cmd.is_empty() {
            return self.parse_escaped_cmd();
        }
        if let Some((chr, lim_loc)) = map_nary(cmd) {
            return self.parse_nary_cmd(chr, lim_loc);
        }
        if let Some(op_text) = map_limit_operator(cmd) {
            return self.parse_limit_op_cmd(op_text);
        }
        match cmd {
            "frac" | "dfrac" | "tfrac" => self.parse_frac_cmd(),
            "binom" | "dbinom" | "tbinom" => self.parse_binom_cmd(),
            "mathrm" => self.parse_styled_group(MathRunStyle::Plain),
            "operatorname" => self.parse_operatorname_cmd(),
            "mathit" => self.parse_styled_group(MathRunStyle::Italic),
            "text" | "textrm" | "mbox" => self.parse_text_cmd(MathRunStyle::NormalText),
            "mathbf" => self.parse_styled_group(MathRunStyle::Bold),
            "boldsymbol" | "bm" => self.parse_styled_group(MathRunStyle::BoldItalic),
            "mathsf" => self.parse_styled_group(MathRunStyle::SansSerif),
            "mathfrak" => self.parse_styled_group(MathRunStyle::Fraktur),
            "mathtt" => self.parse_styled_group(MathRunStyle::Monospace),
            "displaystyle" | "textstyle" | "scriptstyle" | "scriptscriptstyle" => {
                Ok(Expr::Seq(Vec::new()))
            }
            "boxed" => self.parse_boxed_cmd(),
            "prescript" => self.parse_prescript_cmd(),
            "substack" => self.parse_substack_cmd(),
            "mathbb" => self.parse_mapped_font_cmd(map_blackboard_bold, MathRunStyle::Plain),
            "mathcal" => self.parse_mapped_font_cmd(map_calligraphic, MathRunStyle::Italic),
            "bar" | "overline" => self.parse_bar_cmd("top"),
            "underline" => self.parse_bar_cmd("bot"),
            "hat" | "widehat" => self.parse_acc_cmd("\u{0302}"),
            "vec" => self.parse_acc_cmd("\u{20D7}"),
            "tilde" | "widetilde" => self.parse_acc_cmd("\u{0303}"),
            "dot" => self.parse_acc_cmd("\u{0307}"),
            "ddot" => self.parse_acc_cmd("\u{0308}"),
            "underset" => self.parse_lim_cmd(false),
            "overset" => self.parse_lim_cmd(true),
            "overbrace" => self.parse_over_under_brace("⏞", "top"),
            "underbrace" => self.parse_over_under_brace("⏟", "bot"),
            "xrightarrow" | "xleftarrow" => self.parse_xarrow_cmd(cmd),
            "bmod" => Ok(self.parse_bmod_cmd()),
            "sqrt" => self.parse_sqrt_cmd(),
            "left" => self.parse_left_cmd(),
            "begin" => self.parse_begin_cmd(),
            _ => self.parse_symbol_cmd(cmd),
        }
    }

    fn parse_optional_limits_and_sub_sup(&mut self) -> Result<LimitsAndScripts, OmmlError> {
        let mut limits_override: Option<bool> = None;
        let mut sub: Option<Expr> = None;
        let mut sup: Option<Expr> = None;
        loop {
            self.skip_ws();
            if starts_with_command(self.rest(), "limits") {
                self.pos += r"\limits".len();
                limits_override = Some(true);
                continue;
            }
            if starts_with_command(self.rest(), "nolimits") {
                self.pos += r"\nolimits".len();
                limits_override = Some(false);
                continue;
            }
            match self.peek() {
                Some('_') if sub.is_none() => {
                    self.bump();
                    sub = Some(self.parse_script_arg()?);
                }
                Some('^') if sup.is_none() => {
                    self.bump();
                    sup = Some(self.parse_script_arg()?);
                }
                _ => break,
            }
        }
        Ok((limits_override, sub, sup))
    }

    fn read_delim(&mut self) -> Result<String, OmmlError> {
        self.skip_ws();
        let ch = self.bump().ok_or(OmmlError::UnclosedDelimiter)?;
        if ch == '.' {
            return Ok(String::new());
        }
        if ch == '\\' {
            let first = self.peek().ok_or(OmmlError::UnclosedDelimiter)?;
            if first.is_ascii_alphabetic() {
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if c.is_ascii_alphabetic() {
                        self.bump();
                    } else {
                        break;
                    }
                }
                let cmd = &self.src[start..self.pos];
                let mapped = match cmd {
                    "lVert" | "rVert" | "Vert" => "‖",
                    "lvert" | "rvert" | "vert" => "|",
                    "langle" => "⟨",
                    "rangle" => "⟩",
                    "lfloor" => "⌊",
                    "rfloor" => "⌋",
                    "lceil" => "⌈",
                    "rceil" => "⌉",
                    other => return Err(OmmlError::UnsupportedCommand(other.to_string())),
                };
                Ok(mapped.to_string())
            } else {
                let next = self.bump().ok_or(OmmlError::UnclosedDelimiter)?;
                if next == '|' {
                    Ok("‖".to_string())
                } else {
                    Ok(next.to_string())
                }
            }
        } else {
            Ok(ch.to_string())
        }
    }
}

fn collapse_seq(items: Vec<Expr>) -> Expr {
    let mut non_empty: Vec<Expr> = items
        .into_iter()
        .filter(|e| !matches!(e, Expr::Seq(v) if v.is_empty()))
        .collect();
    if non_empty.len() == 1
        && let Some(single) = non_empty.pop()
    {
        return single;
    }
    Expr::Seq(non_empty)
}

fn is_empty_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Seq(items) => items.iter().all(is_empty_expr),
        Expr::Run { text, .. } => text.is_empty(),
        _ => false,
    }
}

fn is_unicode_prime(c: char) -> bool {
    matches!(c, '′' | '″' | '‴' | '⁗')
}

fn is_prime_char(c: char) -> bool {
    c == '\'' || is_unicode_prime(c)
}

fn is_prime_expr(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Run { text, .. } if !text.is_empty() && text.chars().all(is_prime_char)
    )
}

fn finalize_script(
    base: Expr,
    limits_override: Option<bool>,
    sub: Option<Expr>,
    sup: Option<Expr>,
) -> Expr {
    if limits_override == Some(true) {
        wrap_lim_low_upp(base, sub, sup)
    } else {
        wrap_sub_sup(base, sub, sup)
    }
}

fn wrap_sub_sup(base: Expr, sub: Option<Expr>, sup: Option<Expr>) -> Expr {
    match (sub, sup) {
        (Some(s), Some(p)) => Expr::SubSup {
            base: Box::new(base),
            sub: Box::new(s),
            sup: Box::new(p),
        },
        (Some(s), None) => Expr::Sub {
            base: Box::new(base),
            sub: Box::new(s),
        },
        (None, Some(p)) => Expr::Sup {
            base: Box::new(base),
            sup: Box::new(p),
        },
        (None, None) => base,
    }
}

fn wrap_lim_low_upp(base: Expr, sub: Option<Expr>, sup: Option<Expr>) -> Expr {
    match (sub, sup) {
        (Some(s), Some(p)) => Expr::LimUpp {
            base: Box::new(Expr::LimLow {
                base: Box::new(base),
                lim: Box::new(s),
            }),
            lim: Box::new(p),
        },
        (Some(s), None) => Expr::LimLow {
            base: Box::new(base),
            lim: Box::new(s),
        },
        (None, Some(p)) => Expr::LimUpp {
            base: Box::new(base),
            lim: Box::new(p),
        },
        (None, None) => base,
    }
}

fn parse_array_col_spec(spec: &str) -> Vec<&'static str> {
    let mut aligns = Vec::new();
    for ch in spec.chars() {
        match ch {
            'l' => aligns.push("left"),
            'c' => aligns.push("center"),
            'r' => aligns.push("right"),
            _ => {}
        }
    }
    aligns
}

fn map_blackboard_bold(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'A' => '𝔸',
            'B' => '𝔹',
            'C' => 'ℂ',
            'D' => '𝔻',
            'E' => '𝔼',
            'F' => '𝔽',
            'G' => '𝔾',
            'H' => 'ℍ',
            'I' => '𝕀',
            'J' => '𝕁',
            'K' => '𝕂',
            'L' => '𝕃',
            'M' => '𝕄',
            'N' => 'ℕ',
            'O' => '𝕆',
            'P' => 'ℙ',
            'Q' => 'ℚ',
            'R' => 'ℝ',
            'S' => '𝕊',
            'T' => '𝕋',
            'U' => '𝕌',
            'V' => '𝕍',
            'W' => '𝕎',
            'X' => '𝕏',
            'Y' => '𝕐',
            'Z' => 'ℤ',
            'a'..='z' => char::from_u32(0x1D552 + (c as u32 - 'a' as u32)).unwrap_or(c),
            '0'..='9' => char::from_u32(0x1D7D8 + (c as u32 - '0' as u32)).unwrap_or(c),
            other => other,
        })
        .collect()
}

fn map_calligraphic(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'B' => 'ℬ',
            'E' => 'ℰ',
            'F' => 'ℱ',
            'H' => 'ℋ',
            'I' => 'ℐ',
            'L' => 'ℒ',
            'M' => 'ℳ',
            'R' => 'ℛ',
            'A'..='Z' => char::from_u32(0x1D49C + (c as u32 - 'A' as u32)).unwrap_or(c),
            other => other,
        })
        .collect()
}

fn map_nary(cmd: &str) -> Option<(&'static str, NaryLimLoc)> {
    Some(match cmd {
        "sum" => ("∑", NaryLimLoc::UndOvr),
        "prod" => ("∏", NaryLimLoc::UndOvr),
        "bigcup" => ("⋃", NaryLimLoc::UndOvr),
        "bigcap" => ("⋂", NaryLimLoc::UndOvr),
        "int" => ("∫", NaryLimLoc::SubSup),
        "iint" => ("∬", NaryLimLoc::SubSup),
        "iiint" => ("∭", NaryLimLoc::SubSup),
        "oint" => ("∮", NaryLimLoc::SubSup),
        _ => return None,
    })
}

fn map_limit_operator(cmd: &str) -> Option<&'static str> {
    Some(match cmd {
        "lim" => "lim",
        "max" => "max",
        "min" => "min",
        "sup" => "sup",
        "inf" => "inf",
        "limsup" => "lim sup",
        "liminf" => "lim inf",
        "argmax" => "arg max",
        "argmin" => "arg min",
        _ => return None,
    })
}

fn map_symbol(cmd: &str) -> Option<(&'static str, bool)> {
    Some(match cmd {
        "alpha" => ("α", false),
        "beta" => ("β", false),
        "gamma" => ("γ", false),
        "delta" => ("δ", false),
        "epsilon" | "varepsilon" => ("ε", false),
        "zeta" => ("ζ", false),
        "eta" => ("η", false),
        "theta" | "vartheta" => ("θ", false),
        "iota" => ("ι", false),
        "kappa" => ("κ", false),
        "lambda" => ("λ", false),
        "mu" => ("μ", false),
        "nu" => ("ν", false),
        "xi" => ("ξ", false),
        "pi" | "varpi" => ("π", false),
        "rho" | "varrho" => ("ρ", false),
        "sigma" | "varsigma" => ("σ", false),
        "tau" => ("τ", false),
        "upsilon" => ("υ", false),
        "phi" | "varphi" => ("φ", false),
        "chi" => ("χ", false),
        "psi" => ("ψ", false),
        "omega" => ("ω", false),
        "Gamma" => ("Γ", true),
        "Delta" => ("Δ", true),
        "Theta" => ("Θ", true),
        "Lambda" => ("Λ", true),
        "Xi" => ("Ξ", true),
        "Pi" => ("Π", true),
        "Sigma" => ("Σ", true),
        "Phi" => ("Φ", true),
        "Psi" => ("Ψ", true),
        "Omega" => ("Ω", true),
        "partial" => ("∂", false),
        "nabla" => ("∇", true),
        "cdot" => ("·", true),
        "circ" => ("∘", true),
        "prime" => ("′", true),
        "times" => ("×", true),
        "div" => ("÷", true),
        "pm" => ("±", true),
        "mp" => ("∓", true),
        "approx" => ("≈", true),
        "equiv" => ("≡", true),
        "neq" | "ne" => ("≠", true),
        "leq" | "le" => ("≤", true),
        "geq" | "ge" => ("≥", true),
        "sim" => ("∼", true),
        "simeq" => ("≃", true),
        "cong" => ("≅", true),
        "propto" => ("∝", true),
        "infty" => ("∞", true),
        "to" | "rightarrow" => ("→", true),
        "leftarrow" => ("←", true),
        "leftrightarrow" => ("↔", true),
        "Rightarrow" | "implies" => ("⇒", true),
        "Leftarrow" => ("⇐", true),
        "Leftrightarrow" | "iff" => ("⇔", true),
        "mapsto" => ("↦", true),
        "forall" => ("∀", true),
        "exists" => ("∃", true),
        "in" => ("∈", true),
        "notin" => ("∉", true),
        "subset" => ("⊂", true),
        "subseteq" => ("⊆", true),
        "cup" => ("∪", true),
        "cap" => ("∩", true),
        "emptyset" | "varnothing" => ("∅", true),
        "ldots" | "dots" => ("…", true),
        "cdots" => ("⋯", true),
        "vdots" => ("⋮", true),
        "ddots" => ("⋱", true),
        "lVert" | "rVert" | "Vert" => ("‖", true),
        "lvert" | "rvert" | "vert" => ("|", true),
        "langle" => ("⟨", true),
        "rangle" => ("⟩", true),
        "lfloor" => ("⌊", true),
        "rfloor" => ("⌋", true),
        "lceil" => ("⌈", true),
        "rceil" => ("⌉", true),
        "sin" => ("sin", true),
        "cos" => ("cos", true),
        "tan" => ("tan", true),
        "cot" => ("cot", true),
        "sec" => ("sec", true),
        "csc" => ("csc", true),
        "arcsin" => ("arcsin", true),
        "arccos" => ("arccos", true),
        "arctan" => ("arctan", true),
        "sinh" => ("sinh", true),
        "cosh" => ("cosh", true),
        "tanh" => ("tanh", true),
        "log" => ("log", true),
        "ln" => ("ln", true),
        "exp" => ("exp", true),
        "det" => ("det", true),
        "dim" => ("dim", true),
        "ker" => ("ker", true),
        "tr" => ("tr", true),
        "quad" => (" ", true),
        "qquad" => ("  ", true),
        _ => return None,
    })
}

fn emit_expr(expr: &Expr) -> String {
    let mut out = String::new();
    emit_into(expr, &mut out);
    out
}

#[inline(never)]
fn emit_seq_into(items: &[Expr], out: &mut String) {
    let mut acc_text = String::new();
    let mut acc_style: Option<MathRunStyle> = None;
    let mut pending_aln = false;

    let flush =
        |out: &mut String, text: &mut String, st: &mut Option<MathRunStyle>, aln: &mut bool| {
            if !text.is_empty() {
                out.push_str(&emit_run_styled_with_aln(
                    text,
                    st.unwrap_or(MathRunStyle::Italic),
                    *aln,
                ));
                text.clear();
                *st = None;
                *aln = false;
            }
        };

    let flush_empty_aln = |out: &mut String, aln: &mut bool| {
        if *aln {
            out.push_str("<m:r><m:rPr><m:aln/></m:rPr>");
            out.push_str(R_FONTS);
            out.push_str("<m:t/></m:r>");
            *aln = false;
        }
    };

    for item in items {
        match item {
            Expr::Run { text, style } => {
                if text.is_empty() {
                    continue;
                }
                if let Some(s) = acc_style {
                    if s == *style {
                        acc_text.push_str(text);
                    } else {
                        flush(out, &mut acc_text, &mut acc_style, &mut pending_aln);
                        acc_text.push_str(text);
                        acc_style = Some(*style);
                    }
                } else {
                    acc_text.push_str(text);
                    acc_style = Some(*style);
                }
            }
            Expr::Aln => {
                flush(out, &mut acc_text, &mut acc_style, &mut pending_aln);
                flush_empty_aln(out, &mut pending_aln);
                pending_aln = true;
            }
            other => {
                flush(out, &mut acc_text, &mut acc_style, &mut pending_aln);
                flush_empty_aln(out, &mut pending_aln);
                emit_into(other, out);
            }
        }
    }
    flush(out, &mut acc_text, &mut acc_style, &mut pending_aln);
    flush_empty_aln(out, &mut pending_aln);
}

#[inline(never)]
fn emit_frac_into(num: &Expr, den: &Expr, no_bar: bool, out: &mut String) {
    out.push_str("<m:f><m:fPr>");
    if no_bar {
        out.push_str(r#"<m:type m:val="noBar"/>"#);
    }
    out.push_str(CTRL_PR);
    out.push_str("</m:fPr><m:num>");
    emit_into(num, out);
    out.push_str("</m:num><m:den>");
    emit_into(den, out);
    out.push_str("</m:den></m:f>");
}

#[inline(never)]
fn emit_delim_into(beg: &str, sep: Option<&str>, end: &str, parts: &[Expr], out: &mut String) {
    out.push_str(r#"<m:d><m:dPr><m:begChr m:val=""#);
    out.push_str(&escape_xml_attr(beg));
    if let Some(s) = sep {
        out.push_str(r#""/><m:sepChr m:val=""#);
        out.push_str(&escape_xml_attr(s));
    }
    out.push_str(r#""/><m:endChr m:val=""#);
    out.push_str(&escape_xml_attr(end));
    out.push_str(r#""/>"#);
    out.push_str(CTRL_PR);
    out.push_str("</m:dPr>");
    for part in parts {
        out.push_str("<m:e>");
        emit_into(part, out);
        out.push_str("</m:e>");
    }
    out.push_str("</m:d>");
}

#[inline(never)]
fn emit_rad_into(deg: Option<&Expr>, inner: &Expr, out: &mut String) {
    out.push_str("<m:rad><m:radPr>");
    if deg.is_some() {
        out.push_str(r#"<m:degHide m:val="0"/>"#);
    } else {
        out.push_str(r#"<m:degHide m:val="1"/>"#);
    }
    out.push_str(CTRL_PR);
    out.push_str("</m:radPr>");
    if let Some(d) = deg {
        out.push_str("<m:deg>");
        emit_into(d, out);
        out.push_str("</m:deg>");
    } else {
        out.push_str("<m:deg/>");
    }
    out.push_str("<m:e>");
    emit_into(inner, out);
    out.push_str("</m:e></m:rad>");
}

#[inline(never)]
fn emit_nary_into(
    chr: &str,
    lim_loc: NaryLimLoc,
    sub: Option<&Expr>,
    sup: Option<&Expr>,
    body: &Expr,
    out: &mut String,
) {
    let loc = match lim_loc {
        NaryLimLoc::UndOvr => "undOvr",
        NaryLimLoc::SubSup => "subSup",
    };
    out.push_str(r#"<m:nary><m:naryPr><m:chr m:val=""#);
    out.push_str(&escape_xml_attr(chr));
    out.push_str(r#""/><m:limLoc m:val=""#);
    out.push_str(loc);
    out.push_str(r#""/>"#);
    if sub.is_none() {
        out.push_str(r#"<m:subHide m:val="1"/>"#);
    }
    if sup.is_none() {
        out.push_str(r#"<m:supHide m:val="1"/>"#);
    }
    out.push_str(CTRL_PR);
    out.push_str("</m:naryPr>");
    if let Some(s) = sub {
        out.push_str("<m:sub>");
        emit_into(s, out);
        out.push_str("</m:sub>");
    } else {
        out.push_str("<m:sub/>");
    }
    if let Some(p) = sup {
        out.push_str("<m:sup>");
        emit_into(p, out);
        out.push_str("</m:sup>");
    } else {
        out.push_str("<m:sup/>");
    }
    out.push_str("<m:e>");
    emit_into(body, out);
    out.push_str("</m:e></m:nary>");
}

#[inline(never)]
fn emit_matrix_into(
    rows: &[Vec<Expr>],
    default_align: &str,
    col_aligns: &[&str],
    out: &mut String,
) {
    let col_count = rows
        .iter()
        .map(|r| r.len())
        .max()
        .unwrap_or(0)
        .max(col_aligns.len())
        .max(1);
    out.push_str(r#"<m:m><m:mPr><m:plcHide m:val="1"/><m:mcs>"#);
    if col_aligns.is_empty() {
        out.push_str(&format!(
            r#"<m:mc><m:mcPr><m:count m:val="{col_count}"/><m:mcJc m:val="{default_align}"/></m:mcPr></m:mc>"#
        ));
    } else {
        let mut cur_jc = col_aligns.first().copied().unwrap_or(default_align);
        let mut cur_count = 1usize;
        for col_idx in 1..col_count {
            let jc = col_aligns.get(col_idx).copied().unwrap_or(default_align);
            if jc == cur_jc {
                cur_count += 1;
            } else {
                out.push_str(&format!(
                    r#"<m:mc><m:mcPr><m:count m:val="{cur_count}"/><m:mcJc m:val="{cur_jc}"/></m:mcPr></m:mc>"#
                ));
                cur_jc = jc;
                cur_count = 1;
            }
        }
        out.push_str(&format!(
            r#"<m:mc><m:mcPr><m:count m:val="{cur_count}"/><m:mcJc m:val="{cur_jc}"/></m:mcPr></m:mc>"#
        ));
    }
    out.push_str("</m:mcs>");
    out.push_str(CTRL_PR);
    out.push_str("</m:mPr>");
    if rows.is_empty() {
        out.push_str("<m:mr>");
        for _ in 0..col_count {
            out.push_str("<m:e></m:e>");
        }
        out.push_str("</m:mr>");
    } else {
        for row in rows {
            out.push_str("<m:mr>");
            for cell in row {
                out.push_str("<m:e>");
                emit_into(cell, out);
                out.push_str("</m:e>");
            }
            for _ in row.len()..col_count {
                out.push_str("<m:e></m:e>");
            }
            out.push_str("</m:mr>");
        }
    }
    out.push_str("</m:m>");
}

fn emit_into(expr: &Expr, out: &mut String) {
    match expr {
        Expr::Seq(items) => emit_seq_into(items, out),
        Expr::Run { text, style } => {
            if !text.is_empty() {
                out.push_str(&emit_run_styled(text, *style));
            }
        }
        Expr::Frac { num, den, no_bar } => emit_frac_into(num, den, *no_bar, out),
        Expr::Sup { base, sup } => {
            out.push_str("<m:sSup><m:sSupPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:sSupPr><m:e>");
            emit_into(base, out);
            out.push_str("</m:e><m:sup>");
            emit_into(sup, out);
            out.push_str("</m:sup></m:sSup>");
        }
        Expr::Sub { base, sub } => {
            out.push_str("<m:sSub><m:sSubPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:sSubPr><m:e>");
            emit_into(base, out);
            out.push_str("</m:e><m:sub>");
            emit_into(sub, out);
            out.push_str("</m:sub></m:sSub>");
        }
        Expr::SubSup { base, sub, sup } => {
            out.push_str("<m:sSubSup><m:sSubSupPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:sSubSupPr><m:e>");
            emit_into(base, out);
            out.push_str("</m:e><m:sub>");
            emit_into(sub, out);
            out.push_str("</m:sub><m:sup>");
            emit_into(sup, out);
            out.push_str("</m:sup></m:sSubSup>");
        }
        Expr::PreScript(p) => {
            out.push_str("<m:sPre><m:sPrePr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:sPrePr><m:sub>");
            emit_into(&p.sub, out);
            out.push_str("</m:sub><m:sup>");
            emit_into(&p.sup, out);
            out.push_str("</m:sup><m:e>");
            emit_into(&p.base, out);
            out.push_str("</m:e></m:sPre>");
        }
        Expr::Delim(d) => emit_delim_into(&d.beg, d.sep.as_deref(), &d.end, &d.parts, out),
        Expr::BorderBox { inner } => {
            out.push_str("<m:borderBox><m:borderBoxPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:borderBoxPr><m:e>");
            emit_into(inner, out);
            out.push_str("</m:e></m:borderBox>");
        }
        Expr::Bar { pos, inner } => {
            out.push_str(r#"<m:bar><m:barPr><m:pos m:val=""#);
            out.push_str(pos);
            out.push_str(r#""/>"#);
            out.push_str(CTRL_PR);
            out.push_str("</m:barPr><m:e>");
            emit_into(inner, out);
            out.push_str("</m:e></m:bar>");
        }
        Expr::Acc { chr, inner } => {
            out.push_str(r#"<m:acc><m:accPr><m:chr m:val=""#);
            out.push_str(&escape_xml_attr(chr));
            out.push_str(r#""/>"#);
            out.push_str(CTRL_PR);
            out.push_str("</m:accPr><m:e>");
            emit_into(inner, out);
            out.push_str("</m:e></m:acc>");
        }
        Expr::Rad { deg, inner } => emit_rad_into(deg.as_deref(), inner, out),
        Expr::GroupChr(g) => {
            out.push_str(r#"<m:groupChr><m:groupChrPr><m:chr m:val=""#);
            out.push_str(&escape_xml_attr(g.chr));
            out.push_str(r#""/><m:pos m:val=""#);
            out.push_str(g.pos);
            out.push_str(r#""/>"#);
            out.push_str(CTRL_PR);
            out.push_str("</m:groupChrPr><m:e>");
            emit_into(&g.inner, out);
            out.push_str("</m:e></m:groupChr>");
        }
        Expr::Nary(n) => emit_nary_into(
            n.chr,
            n.lim_loc,
            n.sub.as_ref(),
            n.sup.as_ref(),
            &n.body,
            out,
        ),
        Expr::LimLow { base, lim } => {
            out.push_str("<m:limLow><m:limLowPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:limLowPr><m:e>");
            emit_into(base, out);
            out.push_str("</m:e><m:lim>");
            emit_into(lim, out);
            out.push_str("</m:lim></m:limLow>");
        }
        Expr::LimUpp { base, lim } => {
            out.push_str("<m:limUpp><m:limUppPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:limUppPr><m:e>");
            emit_into(base, out);
            out.push_str("</m:e><m:lim>");
            emit_into(lim, out);
            out.push_str("</m:lim></m:limUpp>");
        }
        Expr::Matrix(m) => emit_matrix_into(&m.rows, m.default_align, &m.col_aligns, out),
        Expr::EqArr { lines } => {
            out.push_str("<m:eqArr><m:eqArrPr>");
            out.push_str(CTRL_PR);
            out.push_str("</m:eqArrPr>");
            if lines.is_empty() {
                out.push_str("<m:e></m:e>");
            } else {
                for line in lines {
                    out.push_str("<m:e>");
                    emit_into(line, out);
                    out.push_str("</m:e>");
                }
            }
            out.push_str("</m:eqArr>");
        }
        Expr::Aln => {
            out.push_str("<m:r><m:rPr><m:aln/></m:rPr>");
            out.push_str(R_FONTS);
            out.push_str("<m:t/></m:r>");
        }
    }
}

fn emit_run_styled(text: &str, style: MathRunStyle) -> String {
    emit_run_styled_with_aln(text, style, false)
}

fn emit_run_styled_with_aln(text: &str, style: MathRunStyle, aln: bool) -> String {
    let aln_xml = if aln { "<m:aln/>" } else { "" };
    let rpr = match (style, aln) {
        (MathRunStyle::Italic, false) => String::new(),
        (MathRunStyle::Italic, true) => "<m:rPr><m:aln/></m:rPr>".to_string(),
        (MathRunStyle::Plain, _) => format!(r#"<m:rPr><m:sty m:val="p"/>{aln_xml}</m:rPr>"#),
        (MathRunStyle::NormalText, _) => format!(r#"<m:rPr><m:nor/>{aln_xml}</m:rPr>"#),
        (MathRunStyle::Bold, _) => format!(r#"<m:rPr><m:sty m:val="b"/>{aln_xml}</m:rPr>"#),
        (MathRunStyle::BoldItalic, _) => {
            format!(r#"<m:rPr><m:sty m:val="bi"/>{aln_xml}</m:rPr>"#)
        }
        (MathRunStyle::SansSerif, _) => {
            format!(r#"<m:rPr><m:scr m:val="sans-serif"/><m:sty m:val="p"/>{aln_xml}</m:rPr>"#)
        }
        (MathRunStyle::Fraktur, _) => {
            format!(r#"<m:rPr><m:scr m:val="fraktur"/><m:sty m:val="p"/>{aln_xml}</m:rPr>"#)
        }
        (MathRunStyle::Monospace, _) => {
            format!(r#"<m:rPr><m:scr m:val="monospace"/><m:sty m:val="p"/>{aln_xml}</m:rPr>"#)
        }
    };
    let space_attr = if text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || (style == MathRunStyle::NormalText && text.chars().any(char::is_whitespace))
    {
        r#" xml:space="preserve""#
    } else {
        ""
    };
    format!(
        "<m:r>{rpr}{R_FONTS}<m:t{space_attr}>{}</m:t></m:r>",
        escape_xml_text(text)
    )
}

/// Splits a trailing Nature-style equation number suffix like `#(1)` if present.
fn split_equation_number(input: &str) -> (&str, Option<&str>) {
    let trimmed = input.trim();
    if let Some(hash_idx) = trimmed.rfind("#(")
        && trimmed.ends_with(')')
    {
        let backslash_count = trimmed[..hash_idx]
            .bytes()
            .rev()
            .take_while(|&b| b == b'\\')
            .count();
        if backslash_count % 2 == 0 {
            let eq_body = trimmed[..hash_idx].trim();
            let num = &trimmed[hash_idx + 2..trimmed.len() - 1];
            if !eq_body.is_empty()
                && !num.is_empty()
                && num.chars().all(|c| c.is_ascii_alphanumeric() || c == '.')
            {
                return (eq_body, Some(num));
            }
        }
    }
    (trimmed, None)
}

/// Strips balanced outer math delimiters (`$$...$$` -> `Some(true)` display,
/// `$...$` -> `Some(false)` inline), leaving raw LaTeX (`None`) and `\$`
/// untouched, and returning [`OmmlError::UnclosedDelimiter`] on unmatched `$` / `$$`.
pub fn strip_outer_math_delimiters(input: &str) -> Result<(&str, Option<bool>), OmmlError> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("$$") {
        let mut iter = rest.char_indices();
        while let Some((idx, ch)) = iter.next() {
            if ch == '\\' {
                if iter.next().is_none() {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                continue;
            }
            if ch == '$' {
                if rest[idx..].starts_with("$$") {
                    if idx + 2 == rest.len() {
                        return Ok((rest[..idx].trim(), Some(true)));
                    }
                    return Err(OmmlError::UnclosedDelimiter);
                }
                return Err(OmmlError::UnclosedDelimiter);
            }
        }
        return Err(OmmlError::UnclosedDelimiter);
    }

    if let Some(rest) = trimmed.strip_prefix('$') {
        let mut iter = rest.char_indices();
        while let Some((idx, ch)) = iter.next() {
            if ch == '\\' {
                if iter.next().is_none() {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                continue;
            }
            if ch == '$' {
                if idx + 1 == rest.len() {
                    return Ok((rest[..idx].trim(), Some(false)));
                }
                return Err(OmmlError::UnclosedDelimiter);
            }
        }
        return Err(OmmlError::UnclosedDelimiter);
    }

    let mut iter = trimmed.char_indices();
    while let Some((_, ch)) = iter.next() {
        if ch == '\\' {
            let _ = iter.next();
            continue;
        }
        if ch == '$' {
            return Err(OmmlError::UnclosedDelimiter);
        }
    }
    Ok((trimmed, None))
}

/// Compiles a LaTeX math subset string into Word-native `<m:oMath>` (or
/// `<m:oMathPara>` when `display` is true, supporting right-aligned `#(n)`).
pub fn compile_latex_to_omml(latex: &str, display: bool) -> Result<String, OmmlError> {
    let trimmed = latex.trim();
    if trimmed.is_empty() {
        return Err(OmmlError::EmptyInput);
    }

    let (body_src, eq_num) = if display {
        split_equation_number(trimmed)
    } else {
        (trimmed, None)
    };

    let mut parser = Parser::new(body_src);
    let expr = parser.parse_seq(false, false)?;

    if let Some(num) = eq_num {
        let num_run = emit_run_styled(num, MathRunStyle::Plain);
        let hash_run = emit_run_styled("#", MathRunStyle::Italic);
        if let Expr::EqArr { lines } = &expr {
            let mut lines_xml = String::new();
            if lines.is_empty() {
                lines_xml.push_str(&format!(
                    "<m:e>{hash_run}<m:d><m:dPr>{CTRL_PR}</m:dPr><m:e>{num_run}</m:e></m:d></m:e>"
                ));
            } else {
                for (idx, line) in lines.iter().enumerate() {
                    let line_xml = emit_expr(line);
                    if idx + 1 == lines.len() {
                        lines_xml.push_str(&format!(
                            "<m:e>{line_xml}{hash_run}<m:d><m:dPr>{CTRL_PR}</m:dPr><m:e>{num_run}</m:e></m:d></m:e>"
                        ));
                    } else {
                        lines_xml.push_str(&format!("<m:e>{line_xml}</m:e>"));
                    }
                }
            }
            Ok(format!(
                r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/>{CTRL_PR}</m:eqArrPr>{lines_xml}</m:eqArr></m:oMath></m:oMathPara>"#
            ))
        } else {
            let inner_xml = emit_expr(&expr);
            Ok(format!(
                r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/>{CTRL_PR}</m:eqArrPr><m:e>{inner_xml}{hash_run}<m:d><m:dPr>{CTRL_PR}</m:dPr><m:e>{num_run}</m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#
            ))
        }
    } else if display {
        let inner_xml = emit_expr(&expr);
        Ok(format!(
            "<m:oMathPara><m:oMath>{inner_xml}</m:oMath></m:oMathPara>"
        ))
    } else {
        let inner_xml = emit_expr(&expr);
        Ok(format!("<m:oMath>{inner_xml}</m:oMath>"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint_omml;

    #[test]
    fn compiles_nary_operators_with_sub_sup_limits() {
        let sum_xml = compile_latex_to_omml(r"\sum_{i=1}^{N} x_i + c", false).unwrap();
        assert!(sum_xml.contains(r#"<m:nary>"#));
        assert!(sum_xml.contains(r#"<m:chr m:val="∑"/>"#));
        assert!(sum_xml.contains(r#"<m:limLoc m:val="undOvr"/>"#));
        assert!(lint_omml(&sum_xml).is_empty());

        let int_xml = compile_latex_to_omml(r"\int_0^\infty e^{-x}\,dx", true).unwrap();
        assert!(int_xml.contains(r#"<m:chr m:val="∫"/>"#));
        assert!(int_xml.contains(r#"<m:limLoc m:val="subSup"/>"#));
        assert!(!int_xml.contains("<m:t>,</m:t>"));
        assert!(lint_omml(&int_xml).is_empty());

        for (latex, chr) in [
            (r"\prod_{k=1}^m k", "∏"),
            (r"\iint_D f", "∬"),
            (r"\iiint_V \rho", "∭"),
            (r"\oint_C \mathbf{F}\cdot d\mathbf{r}", "∮"),
            (r"\bigcup_{i=1}^n A_i", "⋃"),
            (r"\bigcap_{i=1}^n B_i", "⋂"),
        ] {
            let xml = compile_latex_to_omml(latex, false).unwrap();
            assert!(
                xml.contains(&format!(r#"<m:chr m:val="{chr}"/>"#)),
                "{latex} => {xml}"
            );
            assert!(lint_omml(&xml).is_empty());
        }
    }

    #[test]
    fn compiles_matrices_and_piecewise_cases() {
        let pmat =
            compile_latex_to_omml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true).unwrap();
        assert!(pmat.contains(r#"<m:begChr m:val="("/>"#));
        assert!(pmat.contains(r#"<m:endChr m:val=")"/>"#));
        assert!(pmat.contains(r#"<m:count m:val="2"/>"#));
        assert!(pmat.contains("<m:mr>"));
        assert!(lint_omml(&pmat).is_empty());

        let bmat =
            compile_latex_to_omml(r"\begin{bmatrix} 1 & 0 \\ 0 & 1 \end{bmatrix}", false).unwrap();
        assert!(bmat.contains(r#"<m:begChr m:val="["/>"#));
        assert!(bmat.contains(r#"<m:endChr m:val="]"/>"#));

        let vmat = compile_latex_to_omml(r"\begin{Vmatrix} x \\ y \end{Vmatrix}", false).unwrap();
        assert!(vmat.contains(r#"<m:begChr m:val="‖"/>"#));

        let cases = compile_latex_to_omml(
            r"f(x) = \begin{cases} x^2, & \text{if } x \ge 0 \\ -x, & \text{otherwise} \end{cases}",
            true,
        )
        .unwrap();
        assert!(cases.contains(r#"<m:begChr m:val="{"/>"#));
        assert!(cases.contains(r#"<m:endChr m:val=""/>"#));
        assert!(cases.contains(r#"<m:mcJc m:val="left"/>"#));
        assert!(cases.contains(r#"<m:t xml:space="preserve">if </m:t>"#));
        assert!(lint_omml(&cases).is_empty());
    }

    #[test]
    fn compiles_limits_accents_nth_roots_delims_and_math_alphabets() {
        let lim = compile_latex_to_omml(r"\lim_{x\to 0} \frac{\sin x}{x}", false).unwrap();
        assert!(lim.contains("<m:limLow>"));
        assert!(lim.contains("<m:t>lim</m:t>"));
        assert!(lim.contains("<m:t>sin</m:t>"));

        let max_lim = compile_latex_to_omml(r"\limsup_{n\to\infty} a_n", false).unwrap();
        assert!(max_lim.contains("<m:limLow>"));
        assert!(max_lim.contains("lim sup"));

        let acc = compile_latex_to_omml(
            r"\vec{v} + \tilde{y} + \dot{x} + \ddot{x} + \overline{z} + \widehat{u}",
            false,
        )
        .unwrap();
        assert!(acc.contains(r#"<m:chr m:val="⃗"/>"#) || acc.contains("\u{20D7}"));
        assert!(acc.contains("\u{0303}"));
        assert!(acc.contains("\u{0307}"));
        assert!(acc.contains("\u{0308}"));
        assert!(acc.contains("<m:bar>"));
        assert!(acc.contains("\u{0302}"));

        let nth = compile_latex_to_omml(r"\sqrt[3]{x^2 + 1}", false).unwrap();
        assert!(nth.contains(r#"<m:degHide m:val="0"/>"#));
        assert!(nth.contains("<m:deg>"));
        assert!(nth.contains("<m:t>3</m:t>"));

        let asym = compile_latex_to_omml(
            r"\left. \frac{df}{dx} \right|_{x=0} + \left\lVert u \right\rVert",
            false,
        )
        .unwrap();
        assert!(asym.contains(r#"<m:begChr m:val=""/>"#));
        assert!(asym.contains(r#"<m:endChr m:val="|"/>"#));
        assert!(asym.contains(r#"<m:begChr m:val="‖"/>"#));
        assert!(asym.contains(r#"<m:endChr m:val="‖"/>"#));

        let alpha = compile_latex_to_omml(
            r"\mathbb{R} + \mathcal{L} + \mathbf{A} + \boldsymbol{\beta}",
            false,
        )
        .unwrap();
        assert!(alpha.contains("ℝ"));
        assert!(alpha.contains("ℒ"));
        assert!(alpha.contains(r#"<m:sty m:val="b"/>"#));
        assert!(alpha.contains(r#"<m:sty m:val="bi"/>"#));
        assert!(lint_omml(&alpha).is_empty());
    }

    #[test]
    fn compiles_aligned_array_overbrace_xrightarrow_binom_and_recursive_styles() {
        let aligned =
            compile_latex_to_omml(r"\begin{aligned} a &= b + 1 \\ c &= d \end{aligned}", true)
                .unwrap();
        assert!(aligned.contains("<m:eqArr>"));
        assert!(aligned.contains(r#"<m:rPr><m:sty m:val="p"/><m:aln/></m:rPr>"#));
        assert!(!aligned.contains("<m:e><m:aln/>"));
        assert_eq!(aligned.matches("<m:e>").count(), 2);
        assert!(lint_omml(&aligned).is_empty());

        let align_star = compile_latex_to_omml(
            r"\begin{align*} x &= 1 \\ y &= \frac{1}{2} \end{align*}",
            true,
        )
        .unwrap();
        assert!(align_star.contains("<m:eqArr>"));
        assert!(!align_star.contains("<m:e><m:aln/>"));
        assert_eq!(align_star.matches("<m:aln/>").count(), 2);
        assert!(lint_omml(&align_star).is_empty());

        let arr = compile_latex_to_omml(
            r"\begin{array}{lcr} a & b & c \\ 1 & 2 & 3 \end{array}",
            true,
        )
        .unwrap();
        assert!(arr.contains("<m:m>"));
        assert!(arr.contains(r#"<m:mcJc m:val="left"/>"#));
        assert!(arr.contains(r#"<m:mcJc m:val="center"/>"#));
        assert!(arr.contains(r#"<m:mcJc m:val="right"/>"#));
        assert!(arr.find("<m:mcs>").unwrap() < arr.find("<m:ctrlPr>").unwrap());
        assert_eq!(arr.matches("<m:mr>").count(), 2);
        assert!(lint_omml(&arr).is_empty());

        let ob = compile_latex_to_omml(r"\overbrace{a+b}^{n}", false).unwrap();
        assert!(ob.contains("<m:limUpp>"));
        assert!(ob.contains("<m:groupChr>"));
        assert!(ob.contains(r#"<m:chr m:val="⏞"/>"#));
        assert!(ob.contains(r#"<m:pos m:val="top"/>"#));

        let ub = compile_latex_to_omml(r"\underbrace{x+y}_{k}", false).unwrap();
        assert!(ub.contains("<m:limLow>"));
        assert!(ub.contains("<m:groupChr>"));
        assert!(ub.contains(r#"<m:chr m:val="⏟"/>"#));
        assert!(ub.contains(r#"<m:pos m:val="bot"/>"#));

        let xra = compile_latex_to_omml(r"\xrightarrow[n\to\infty]{f}", false).unwrap();
        assert!(xra.contains("<m:limUpp>"));
        assert!(xra.contains("<m:limLow>"));
        assert!(xra.contains("<m:t>→</m:t>"));

        let xla = compile_latex_to_omml(r"\xleftarrow{g}", false).unwrap();
        assert!(xla.contains("<m:limUpp>"));
        assert!(xla.contains("<m:t>←</m:t>"));

        let binom = compile_latex_to_omml(r"\binom{n}{k}", false).unwrap();
        assert!(binom.contains(r#"<m:begChr m:val="("/>"#));
        assert!(binom.contains(r#"<m:endChr m:val=")"/>"#));
        assert!(binom.contains(r#"<m:type m:val="noBar"/>"#));
        assert!(lint_omml(&binom).is_empty());

        let txt =
            compile_latex_to_omml(r"\text{for all } x + \textrm{if} + \mbox{end}", false).unwrap();
        assert!(txt.contains(r#"<m:rPr><m:nor/></m:rPr>"#));
        assert!(txt.contains(r#"<m:t xml:space="preserve">for all </m:t>"#));

        let nested =
            compile_latex_to_omml(r"\mathrm{\frac{d}{dt}} + \mathbf{\left(x_i\right)}", false)
                .unwrap();
        assert!(!nested.contains("<m:nor/>"));
        assert!(nested.contains(r#"<m:sty m:val="p"/>"#));
        assert!(nested.contains(r#"<m:sty m:val="b"/>"#));
        assert!(lint_omml(&nested).is_empty());
    }

    #[test]
    fn enforces_max_omml_depth_on_nested_latex() {
        assert!(std::mem::size_of::<Expr>() <= 40);
        let mut at_limit = String::from("x");
        for _ in 0..MAX_OMML_DEPTH {
            at_limit = format!("{{{at_limit}}}");
        }
        assert!(compile_latex_to_omml(&at_limit, false).is_ok());

        let too_deep_braces = format!("{{{at_limit}}}");
        assert!(matches!(
            compile_latex_to_omml(&too_deep_braces, false),
            Err(OmmlError::NestingLimitExceeded)
        ));

        let mut deep_frac = String::from("1");
        for _ in 0..=MAX_OMML_DEPTH {
            deep_frac = format!(r"\frac{{{deep_frac}}}{{2}}");
        }
        assert!(matches!(
            compile_latex_to_omml(&deep_frac, false),
            Err(OmmlError::NestingLimitExceeded)
        ));

        let mut deep_sqrt = String::from("x");
        for _ in 0..=MAX_OMML_DEPTH {
            deep_sqrt = format!(r"\sqrt{{{deep_sqrt}}}");
        }
        assert!(matches!(
            compile_latex_to_omml(&deep_sqrt, false),
            Err(OmmlError::NestingLimitExceeded)
        ));

        let mut deep_delim = String::from("x");
        for _ in 0..=MAX_OMML_DEPTH {
            deep_delim = format!(r"\left({deep_delim}\right)");
        }
        assert!(matches!(
            compile_latex_to_omml(&deep_delim, false),
            Err(OmmlError::NestingLimitExceeded)
        ));
    }

    #[test]
    fn compiles_substack_boxed_middle_prescript_and_math_scripts_passing_lint() {
        let sub =
            compile_latex_to_omml(r"\sum_{\substack{i=1 \\ i\neq j}}^{n} a_{ij}", false).unwrap();
        assert!(sub.contains(r#"<m:type m:val="noBar"/>"#));
        assert!(crate::lint::lint_omml(&sub).is_empty());

        let sub3 = compile_latex_to_omml(r"\sum_{\substack{a=1 \\ b=2 \\ c=3}} x", false).unwrap();
        assert!(sub3.contains("<m:m>"));
        assert!(crate::lint::lint_omml(&sub3).is_empty());

        let boxed = compile_latex_to_omml(r"\boxed{E = mc^2}", true).unwrap();
        assert!(boxed.contains("<m:borderBox>"));
        assert!(boxed.contains("<m:borderBoxPr>"));
        assert!(crate::lint::lint_omml(&boxed).is_empty());

        let braket = compile_latex_to_omml(
            r"\left\langle \psi \middle| H \middle| \phi \right\rangle",
            false,
        )
        .unwrap();
        assert!(braket.contains(r#"<m:begChr m:val="⟨"/>"#));
        assert!(braket.contains(r#"<m:sepChr m:val="|"/>"#));
        assert!(braket.contains(r#"<m:endChr m:val="⟩"/>"#));
        assert!(crate::lint::lint_omml(&braket).is_empty());

        let cond = compile_latex_to_omml(r"P\left(A \middle| B\right)", false).unwrap();
        assert!(cond.contains(r#"<m:sepChr m:val="|"/>"#));
        assert!(crate::lint::lint_omml(&cond).is_empty());

        let pre = compile_latex_to_omml(r"\prescript{238}{92}{U}", false).unwrap();
        assert!(pre.contains("<m:sPre>"));
        assert!(pre.contains("<m:sub>"));
        assert!(pre.contains("<m:sup>"));
        assert!(crate::lint::lint_omml(&pre).is_empty());

        let scripts =
            compile_latex_to_omml(r"\mathsf{T} + \mathfrak{g} + \mathtt{buf}", false).unwrap();
        assert!(scripts.contains(r#"<m:scr m:val="sans-serif"/>"#));
        assert!(scripts.contains(r#"<m:scr m:val="fraktur"/>"#));
        assert!(scripts.contains(r#"<m:scr m:val="monospace"/>"#));
        assert!(crate::lint::lint_omml(&scripts).is_empty());
    }

    #[test]
    fn compiles_limits_nolimits_displaystyle_operatorname_star_and_envs() {
        let sum_lim = compile_latex_to_omml(r"\sum\limits_{i=1}^n x_i", false).unwrap();
        assert!(sum_lim.contains(r#"<m:limLoc m:val="undOvr"/>"#));
        assert!(lint_omml(&sum_lim).is_empty());

        let sum_nolim = compile_latex_to_omml(r"\sum\nolimits_{i=1}^n x_i", true).unwrap();
        assert!(sum_nolim.contains(r#"<m:limLoc m:val="subSup"/>"#));
        assert!(lint_omml(&sum_nolim).is_empty());

        let int_lim = compile_latex_to_omml(r"\int\limits_0^\infty e^{-x}\,dx", false).unwrap();
        assert!(int_lim.contains(r#"<m:limLoc m:val="undOvr"/>"#));
        assert!(lint_omml(&int_lim).is_empty());

        let int_nolim = compile_latex_to_omml(r"\int\nolimits_a^b f(x)\,dx", true).unwrap();
        assert!(int_nolim.contains(r#"<m:limLoc m:val="subSup"/>"#));
        assert!(lint_omml(&int_nolim).is_empty());

        let lim_nolim = compile_latex_to_omml(r"\lim\nolimits_{x\to 0} f(x)", false).unwrap();
        assert!(lim_nolim.contains("<m:sSub>"));
        assert!(!lim_nolim.contains("<m:limLow>"));
        assert!(lint_omml(&lim_nolim).is_empty());

        let ds = compile_latex_to_omml(
            r"\displaystyle \frac{\displaystyle \sum_{i=1}^n \displaystyle -a_i}{\displaystyle n}",
            false,
        )
        .unwrap();
        assert!(ds.contains("<m:f>"));
        assert!(ds.contains("<m:nary>"));
        assert!(ds.contains("−"));
        assert!(lint_omml(&ds).is_empty());

        let argmax = compile_latex_to_omml(r"\operatorname*{argmax}_{x\in X} f(x)", true).unwrap();
        assert!(argmax.contains("<m:limLow>"));
        assert!(argmax.contains(r#"<m:sty m:val="p"/>"#));
        assert!(argmax.contains("<m:t>argmax</m:t>"));
        assert!(lint_omml(&argmax).is_empty());

        let argmax_both =
            compile_latex_to_omml(r"\operatorname*{arg\,max}_{i=1}^{N} a_i", true).unwrap();
        assert!(argmax_both.contains("<m:limUpp>"));
        assert!(argmax_both.contains("<m:limLow>"));
        assert!(argmax_both.contains("<m:t>arg max</m:t>"));
        assert!(lint_omml(&argmax_both).is_empty());

        let argmax_nolim =
            compile_latex_to_omml(r"\operatorname*{argmax}\nolimits_{x} f(x)", false).unwrap();
        assert!(argmax_nolim.contains("<m:sSub>"));
        assert!(!argmax_nolim.contains("<m:limLow>"));

        let argmax_bare = compile_latex_to_omml(r"\operatorname*{argmax}(f)", false).unwrap();
        assert!(!argmax_bare.contains("<m:limLow>"));
        assert!(argmax_bare.contains("<m:t>argmax</m:t>"));

        let op_plain = compile_latex_to_omml(r"\operatorname{sgn}_0(x)", false).unwrap();
        assert!(op_plain.contains("<m:sSub>"));
        assert!(!op_plain.contains("<m:limLow>"));

        let split_xml =
            compile_latex_to_omml(r"\begin{split} a &= b + c \\ &= d \end{split}", true).unwrap();
        assert_eq!(split_xml.matches("<m:eqArr>").count(), 1);
        assert_eq!(split_xml.matches("<m:aln/>").count(), 2);
        assert!(lint_omml(&split_xml).is_empty());

        let gather_xml =
            compile_latex_to_omml(r"\begin{gather} x = 1 \\ y = 2 \end{gather}", true).unwrap();
        assert_eq!(gather_xml.matches("<m:eqArr>").count(), 1);
        assert_eq!(gather_xml.matches("<m:e>").count(), 2);
        assert!(!gather_xml.contains("<m:aln/>"));
        assert!(lint_omml(&gather_xml).is_empty());

        let small_mat = compile_latex_to_omml(
            r"\left(\begin{smallmatrix} a & b \\ c & d \end{smallmatrix}\right)",
            false,
        )
        .unwrap();
        assert!(small_mat.contains("<m:d>"));
        assert!(small_mat.contains("<m:m>"));
        assert_eq!(small_mat.matches("<m:mr>").count(), 2);
        assert!(lint_omml(&small_mat).is_empty());
    }

    #[test]
    fn preserves_nested_style_scoping_and_avoids_double_eqarr_on_numbered_aligned() {
        let rm_bf = compile_latex_to_omml(r"\mathrm{a+\mathbf{b}+c}", false).unwrap();
        assert!(rm_bf.contains(r#"<m:rPr><m:sty m:val="p"/></m:rPr>"#));
        assert!(rm_bf.contains(r#"<m:rPr><m:sty m:val="b"/></m:rPr>"#));
        assert!(rm_bf.contains("<m:t>a+</m:t>"));
        assert!(rm_bf.contains("<m:t>b</m:t>"));
        assert!(rm_bf.contains("<m:t>+c</m:t>"));
        assert!(lint_omml(&rm_bf).is_empty());

        let bf_rm_bm =
            compile_latex_to_omml(r"\mathbf{a+\mathrm{b}+\boldsymbol{c}}", false).unwrap();
        assert!(bf_rm_bm.contains(r#"<m:sty m:val="b"/>"#));
        assert!(bf_rm_bm.contains(r#"<m:sty m:val="p"/>"#));
        assert!(bf_rm_bm.contains(r#"<m:sty m:val="bi"/>"#));
        assert!(lint_omml(&bf_rm_bm).is_empty());

        let bf_it = compile_latex_to_omml(r"\mathbf{A+\mathit{x}}", false).unwrap();
        assert!(bf_it.contains(r#"<m:sty m:val="b"/>"#));
        assert!(bf_it.contains(&format!("{R_FONTS}<m:t>x</m:t>")));
        assert!(lint_omml(&bf_it).is_empty());

        let rm_txt = compile_latex_to_omml(r"\mathrm{\text{hi}+x}", false).unwrap();
        assert!(rm_txt.contains(r#"<m:rPr><m:nor/></m:rPr>"#));
        assert!(rm_txt.contains(r#"<m:rPr><m:sty m:val="p"/></m:rPr>"#));
        assert!(lint_omml(&rm_txt).is_empty());

        let numbered_aligned = compile_latex_to_omml(
            r"\begin{aligned} a &= b + 1 \\ c &= d \end{aligned} #(1)",
            true,
        )
        .unwrap();
        assert_eq!(numbered_aligned.matches("<m:eqArr>").count(), 1);
        assert!(numbered_aligned.contains(r#"<m:maxDist m:val="1"/>"#));
        assert!(numbered_aligned.contains("<m:t>#</m:t>"));
        assert!(numbered_aligned.contains("<m:t>1</m:t>"));
        assert!(lint_omml(&numbered_aligned).is_empty());

        let numbered_split =
            compile_latex_to_omml(r"\begin{split} x &= 1 \\ y &= 2 \end{split} #(2)", true)
                .unwrap();
        assert_eq!(numbered_split.matches("<m:eqArr>").count(), 1);
        assert!(lint_omml(&numbered_split).is_empty());
    }

    #[test]
    fn strip_outer_math_delimiters_handles_inline_display_escapes_and_errors() {
        assert_eq!(strip_outer_math_delimiters(r"x^2").unwrap(), ("x^2", None));
        assert_eq!(
            strip_outer_math_delimiters(r"  \$5 + x  ").unwrap(),
            (r"\$5 + x", None)
        );
        assert_eq!(
            strip_outer_math_delimiters(r"$ x^2 + y $").unwrap(),
            ("x^2 + y", Some(false))
        );
        assert_eq!(
            strip_outer_math_delimiters(r"$$ \frac{a}{b} #(1) $$").unwrap(),
            (r"\frac{a}{b} #(1)", Some(true))
        );
        assert_eq!(
            strip_outer_math_delimiters(r"$a + \$5$").unwrap(),
            (r"a + \$5", Some(false))
        );
        assert_eq!(
            strip_outer_math_delimiters(r"$$a + \$5$$").unwrap(),
            (r"a + \$5", Some(true))
        );
        assert_eq!(
            strip_outer_math_delimiters(r"$x\\$").unwrap(),
            (r"x\\", Some(false))
        );
        assert_eq!(
            strip_outer_math_delimiters(r"$$x\\$$").unwrap(),
            (r"x\\", Some(true))
        );

        for bad in [
            "$",
            "$$",
            "$x^2",
            "$$x^2",
            "$$x^2$",
            "$x^2$$",
            "x^2$",
            "$a$ + $b$",
            "$$a$$ + $$b$$",
            "$$a$ + $b$$",
            r"$a\$",
            r"$$a\$$",
        ] {
            assert!(
                matches!(
                    strip_outer_math_delimiters(bad),
                    Err(OmmlError::UnclosedDelimiter)
                ),
                "expected UnclosedDelimiter for {bad:?}"
            );
        }

        // Literal `\$` still compiles cleanly after delimiter stripping.
        let (stripped, disp) = strip_outer_math_delimiters(r"\$5").unwrap();
        assert_eq!(disp, None);
        let xml = compile_latex_to_omml(stripped, false).unwrap();
        assert!(xml.contains("<m:t>$5</m:t>"));
    }

    #[test]
    fn compiles_prime_dots_bmod_circ_and_keeps_mathrm_separate_from_digits_ops_and_delims() {
        let prime = compile_latex_to_omml(r"\prime", false).unwrap();
        assert!(prime.contains(r#"<m:sty m:val="p"/>"#));
        assert!(prime.contains("<m:t>′</m:t>"));
        assert!(lint_omml(&prime).is_empty());

        let x_prime = compile_latex_to_omml(r"x^{\prime}", false).unwrap();
        assert!(x_prime.contains("<m:sSup>"));
        assert!(x_prime.contains("<m:t>′</m:t>"));
        assert!(lint_omml(&x_prime).is_empty());

        let uv_prime = compile_latex_to_omml(r"u^{\prime}v^{\prime}", false).unwrap();
        assert_eq!(uv_prime.matches("<m:sSup>").count(), 2);
        assert_eq!(uv_prime.matches("<m:t>′</m:t>").count(), 2);
        assert!(lint_omml(&uv_prime).is_empty());

        let dots = compile_latex_to_omml(r"a_1 + \dots + a_n", false).unwrap();
        assert!(dots.contains("…"));
        assert!(lint_omml(&dots).is_empty());

        let bmod = compile_latex_to_omml(r"17 \bmod 5", false).unwrap();
        assert!(bmod.contains(r#"<m:t xml:space="preserve"> mod </m:t>"#));
        assert!(bmod.contains("<m:t>17</m:t>"));
        assert!(bmod.contains("<m:t>5</m:t>"));
        assert!(!bmod.contains("17 mod 5"));
        assert!(lint_omml(&bmod).is_empty());

        let circ = compile_latex_to_omml(r"(f \circ g)(x) + 90^{\circ}", false).unwrap();
        assert_eq!(circ.matches("∘").count(), 2);
        assert!(lint_omml(&circ).is_empty());

        let hours = compile_latex_to_omml(r"s=1\text{–}12\ \mathrm{h}", false).unwrap();
        assert!(hours.contains(r#"<m:t xml:space="preserve">12 </m:t>"#));
        assert!(hours.contains("<m:t>h</m:t>"));
        assert!(!hours.contains("12 h"));
        assert!(lint_omml(&hours).is_empty());

        let pressure = compile_latex_to_omml(r"p_0=1000\ \mathrm{hPa}", false).unwrap();
        assert!(pressure.contains(r#"<m:t xml:space="preserve">=1000 </m:t>"#));
        assert!(pressure.contains("<m:t>hPa</m:t>"));
        assert!(!pressure.contains("=1000 hPa"));
        assert!(lint_omml(&pressure).is_empty());

        let foo = compile_latex_to_omml(r"\mathrm{FOO}(\phi)", false).unwrap();
        assert!(foo.contains("<m:t>FOO</m:t>"));
        assert!(foo.contains("<m:t>(</m:t>"));
        assert!(!foo.contains("FOO("));
        assert!(lint_omml(&foo).is_empty());

        let single_rm = compile_latex_to_omml(r"\mathrm{A}(\phi)", false).unwrap();
        assert!(single_rm.contains("<m:t>A</m:t>"));
        assert!(single_rm.contains("<m:t>(</m:t>"));
        assert!(!single_rm.contains("A("));
        assert!(lint_omml(&single_rm).is_empty());
    }

    #[test]
    fn compiles_nary_inside_left_middle_right_delimiters() {
        let sum_set =
            compile_latex_to_omml(r"\left\{ \sum_{i=1}^n x_i \middle| x_i > 0 \right\}", false)
                .unwrap();
        assert!(sum_set.contains(r#"<m:begChr m:val="{"/>"#));
        assert!(sum_set.contains(r#"<m:sepChr m:val="|"/>"#));
        assert!(sum_set.contains(r#"<m:endChr m:val="}"/>"#));
        assert!(sum_set.contains(r#"<m:chr m:val="∑"/>"#));
        assert!(sum_set.contains("</m:nary></m:e><m:e>"));
        assert!(lint_omml(&sum_set).is_empty());

        let int_braket = compile_latex_to_omml(
            r"\left\langle \int_0^1 f(x)\,dx \middle| g \right\rangle",
            false,
        )
        .unwrap();
        assert!(int_braket.contains(r#"<m:begChr m:val="⟨"/>"#));
        assert!(int_braket.contains(r#"<m:sepChr m:val="|"/>"#));
        assert!(int_braket.contains(r#"<m:endChr m:val="⟩"/>"#));
        assert!(int_braket.contains(r#"<m:chr m:val="∫"/>"#));
        assert!(int_braket.contains("</m:nary></m:e><m:e>"));
        assert!(lint_omml(&int_braket).is_empty());

        let paren_sum = compile_latex_to_omml(
            r"\left\{ \sum_{i=1}^n (x_i + y_i) \middle| y_i > 0 \right\}",
            false,
        )
        .unwrap();
        assert!(paren_sum.contains(r#"<m:sepChr m:val="|"/>"#));
        assert!(paren_sum.contains("</m:nary></m:e><m:e>"));
        assert!(lint_omml(&paren_sum).is_empty());

        let nested_delim = compile_latex_to_omml(
            r"\left\{ \sum_{i=1}^n \left( x_i \middle| y_i \right) \middle| z > 0 \right\}",
            false,
        )
        .unwrap();
        assert_eq!(nested_delim.matches("<m:d>").count(), 2);
        assert_eq!(nested_delim.matches(r#"<m:sepChr m:val="|"/>"#).count(), 2);
        assert!(nested_delim.contains("</m:nary></m:e><m:e>"));
        assert!(lint_omml(&nested_delim).is_empty());

        let multi_mid_int = compile_latex_to_omml(
            r"\left[ \int_a^b f(t)\,dt \middle\| f \middle\| g \right]",
            true,
        )
        .unwrap();
        assert!(multi_mid_int.contains(r#"<m:begChr m:val="["/>"#));
        assert!(multi_mid_int.contains(r#"<m:sepChr m:val="‖"/>"#));
        assert!(multi_mid_int.contains(r#"<m:endChr m:val="]"/>"#));
        assert!(multi_mid_int.contains("</m:nary></m:e><m:e>"));
        assert!(lint_omml(&multi_mid_int).is_empty());
    }

    #[test]
    fn compiles_nary_inside_sqrt_degree_and_tracks_bracket_depth() {
        let sqrt_sum = compile_latex_to_omml(r"\sqrt[\sum_{i=1}^n a_i]{x}", false).unwrap();
        assert!(sqrt_sum.contains(r#"<m:degHide m:val="0"/>"#));
        assert!(sqrt_sum.contains("<m:deg><m:nary>"));
        assert!(sqrt_sum.contains("<m:e><m:r>"));
        assert!(lint_omml(&sqrt_sum).is_empty());

        let sqrt_nested_brackets =
            compile_latex_to_omml(r"\sqrt[\sum_{i=1}^n [a_i + b_i]]{x}", false).unwrap();
        assert!(sqrt_nested_brackets.contains("<m:deg><m:nary>"));
        assert!(sqrt_nested_brackets.contains("<m:t>[</m:t>"));
        assert!(sqrt_nested_brackets.contains("<m:t>]</m:t>"));
        assert!(lint_omml(&sqrt_nested_brackets).is_empty());

        let xarrow_sum =
            compile_latex_to_omml(r"\xrightarrow[\sum_{i=1}^n a_i]{f}", false).unwrap();
        assert!(xarrow_sum.contains("<m:limLow>"));
        assert!(xarrow_sum.contains("<m:lim><m:nary>"));
        assert!(lint_omml(&xarrow_sum).is_empty());

        let sum_bracket_body = compile_latex_to_omml(r"\sum_{i=1}^n f[i] + c", false).unwrap();
        assert!(sum_bracket_body.contains("</m:nary><m:r>"));
        assert!(lint_omml(&sum_bracket_body).is_empty());
    }

    #[test]
    fn compiles_primes_with_subscripts_unicode_primes_and_chained_scripts() {
        let u_sub_prime = compile_latex_to_omml(r"u_1'", false).unwrap();
        let u_prime_sub = compile_latex_to_omml(r"u'_1", false).unwrap();
        assert!(u_sub_prime.contains("<m:sSubSup>"));
        assert_eq!(u_sub_prime, u_prime_sub);
        assert!(u_sub_prime.contains(r#"<m:sty m:val="p"/>"#));
        assert!(u_sub_prime.contains("<m:t>'</m:t>"));
        assert!(!u_sub_prime.contains("</m:sSub><m:r>"));
        assert!(lint_omml(&u_sub_prime).is_empty());

        let u_sub_dprime = compile_latex_to_omml(r"u_1''", false).unwrap();
        let u_dprime_sub = compile_latex_to_omml(r"u''_1", false).unwrap();
        assert!(u_sub_dprime.contains("<m:sSubSup>"));
        assert_eq!(u_sub_dprime, u_dprime_sub);
        assert!(u_sub_dprime.contains("<m:t>''</m:t>"));
        assert!(lint_omml(&u_sub_dprime).is_empty());

        let u_uni_sub_prime = compile_latex_to_omml("u_1′", false).unwrap();
        let u_uni_prime_sub = compile_latex_to_omml("u′_1", false).unwrap();
        assert!(u_uni_sub_prime.contains("<m:sSubSup>"));
        assert_eq!(u_uni_sub_prime, u_uni_prime_sub);
        assert!(u_uni_sub_prime.contains("<m:t>′"));
        assert!(lint_omml(&u_uni_sub_prime).is_empty());

        let u_uni_prime = compile_latex_to_omml("u′", false).unwrap();
        assert!(u_uni_prime.contains("<m:sSup>"));
        assert!(u_uni_prime.contains("′"));
        assert!(lint_omml(&u_uni_prime).is_empty());

        let u_braced_prime = compile_latex_to_omml(r"u^{'}", false).unwrap();
        assert_eq!(u_braced_prime, compile_latex_to_omml(r"u'", false).unwrap());

        let u_braced_dprime = compile_latex_to_omml(r"u^{''}", false).unwrap();
        assert_eq!(
            u_braced_dprime,
            compile_latex_to_omml(r"u''", false).unwrap()
        );
        assert_eq!(u_braced_dprime.matches("<m:sSup>").count(), 1);

        let u_braced_uni_dprime = compile_latex_to_omml("u^{′′}", false).unwrap();
        assert_eq!(
            u_braced_uni_dprime,
            compile_latex_to_omml(r"u^{\prime\prime}", false).unwrap()
        );
        assert_eq!(u_braced_uni_dprime.matches("<m:sSup>").count(), 1);

        let u_double_prime_char = compile_latex_to_omml("u″", false).unwrap();
        assert_eq!(
            u_double_prime_char,
            compile_latex_to_omml("u^″", false).unwrap()
        );
        assert!(u_double_prime_char.contains(r#"<m:sty m:val="p"/>"#));

        let chained_sup = compile_latex_to_omml(r"a^b^c", false).unwrap();
        assert_eq!(chained_sup.matches("<m:sSup>").count(), 2);
        assert!(!chained_sup.contains('^'));
        assert!(lint_omml(&chained_sup).is_empty());

        let chained_sub = compile_latex_to_omml(r"a_b_c", false).unwrap();
        assert_eq!(chained_sub.matches("<m:sSub>").count(), 2);
        assert!(!chained_sub.contains('_'));
        assert!(lint_omml(&chained_sub).is_empty());

        let prime_then_sup = compile_latex_to_omml(r"u'^2", false).unwrap();
        assert_eq!(prime_then_sup.matches("<m:sSup>").count(), 2);
        assert!(lint_omml(&prime_then_sup).is_empty());

        let mut too_many_sups = String::from("a");
        for _ in 0..=MAX_OMML_DEPTH {
            too_many_sups.push_str("^b");
        }
        assert!(matches!(
            compile_latex_to_omml(&too_many_sups, false),
            Err(OmmlError::NestingLimitExceeded)
        ));
    }

    #[test]
    fn preserves_escaped_hash_before_parens_and_emits_schema_valid_empty_matrix_and_aligned() {
        let escaped_num = compile_latex_to_omml(r"x + \#(1)", true).unwrap();
        assert!(!escaped_num.contains("<m:eqArr>"));
        assert!(!escaped_num.contains("<m:maxDist"));
        assert!(escaped_num.contains("#(1)</m:t>"));
        assert!(lint_omml(&escaped_num).is_empty());

        let only_escaped = compile_latex_to_omml(r"\#(1)", true).unwrap();
        assert!(!only_escaped.contains("<m:eqArr>"));
        assert!(only_escaped.contains("#(1)</m:t>"));
        assert!(lint_omml(&only_escaped).is_empty());

        let double_bs_num = compile_latex_to_omml(r"x\\ #(1)", true).unwrap();
        assert!(double_bs_num.contains("<m:eqArr>"));
        assert!(double_bs_num.contains(r#"<m:maxDist m:val="1"/>"#));
        assert!(lint_omml(&double_bs_num).is_empty());

        let empty_pmat = compile_latex_to_omml(r"\begin{pmatrix}\end{pmatrix}", true).unwrap();
        assert!(empty_pmat.contains("<m:m>"));
        assert_eq!(empty_pmat.matches("<m:mr>").count(), 1);
        assert_eq!(empty_pmat.matches("<m:e></m:e>").count(), 1);
        assert!(lint_omml(&empty_pmat).is_empty());

        let empty_arr = compile_latex_to_omml(r"\begin{array}{lcr}\end{array}", true).unwrap();
        assert!(empty_arr.contains("<m:m>"));
        assert_eq!(empty_arr.matches("<m:mr>").count(), 1);
        assert_eq!(empty_arr.matches("<m:e></m:e>").count(), 3);
        assert!(lint_omml(&empty_arr).is_empty());

        let empty_aligned = compile_latex_to_omml(r"\begin{aligned}\end{aligned}", true).unwrap();
        assert!(empty_aligned.contains("<m:eqArr>"));
        assert_eq!(empty_aligned.matches("<m:e></m:e>").count(), 1);
        assert!(lint_omml(&empty_aligned).is_empty());

        let empty_aligned_num =
            compile_latex_to_omml(r"\begin{aligned}\end{aligned} #(1)", true).unwrap();
        assert_eq!(empty_aligned_num.matches("<m:eqArr>").count(), 1);
        assert!(empty_aligned_num.contains("<m:t>#</m:t>"));
        assert!(empty_aligned_num.contains("<m:t>1</m:t>"));
        assert!(lint_omml(&empty_aligned_num).is_empty());
    }

    #[test]
    fn compiles_trailing_scripts_on_overset_underset_and_xarrow() {
        let over_sup = compile_latex_to_omml(r"\overset{a}{b}^2", false).unwrap();
        assert!(over_sup.starts_with("<m:oMath><m:sSup>"));
        assert!(over_sup.contains("</m:sSupPr><m:e><m:limUpp>"));
        assert!(!over_sup.contains("<m:t>^</m:t>"));
        assert!(lint_omml(&over_sup).is_empty());

        let under_sub = compile_latex_to_omml(r"\underset{a}{b}_i", false).unwrap();
        assert!(under_sub.starts_with("<m:oMath><m:sSub>"));
        assert!(under_sub.contains("</m:sSubPr><m:e><m:limLow>"));
        assert!(!under_sub.contains("<m:t>_</m:t>"));
        assert!(lint_omml(&under_sub).is_empty());

        let over_sub_sup = compile_latex_to_omml(r"\overset{a}{b}_i^2", false).unwrap();
        assert!(over_sub_sup.starts_with("<m:oMath><m:sSubSup>"));
        assert!(over_sub_sup.contains("</m:sSubSupPr><m:e><m:limUpp>"));
        assert!(!over_sub_sup.contains("<m:t>_</m:t>"));
        assert!(!over_sub_sup.contains("<m:t>^</m:t>"));
        assert!(lint_omml(&over_sub_sup).is_empty());

        let under_prime = compile_latex_to_omml(r"\underset{a}{b}'", false).unwrap();
        assert!(under_prime.starts_with("<m:oMath><m:sSup>"));
        assert!(under_prime.contains("</m:sSupPr><m:e><m:limLow>"));
        assert!(under_prime.contains("<m:t>'</m:t>"));
        assert!(lint_omml(&under_prime).is_empty());

        let xarrow_sup = compile_latex_to_omml(r"\xrightarrow[n\to\infty]{f}^2", false).unwrap();
        assert!(xarrow_sup.starts_with("<m:oMath><m:sSup>"));
        assert!(xarrow_sup.contains("</m:sSupPr><m:e><m:limUpp>"));
        assert!(!xarrow_sup.contains("<m:t>^</m:t>"));
        assert!(lint_omml(&xarrow_sup).is_empty());

        let braced_nary_sup = compile_latex_to_omml(r"{\sum_{i=1}^n a_i}^2", false).unwrap();
        assert!(braced_nary_sup.starts_with("<m:oMath><m:sSup>"));
        assert!(braced_nary_sup.contains("</m:sSupPr><m:e><m:nary>"));
        assert!(!braced_nary_sup.contains("<m:t>^</m:t>"));
        assert!(lint_omml(&braced_nary_sup).is_empty());
    }
}
