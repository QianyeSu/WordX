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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NaryLimLoc {
    UndOvr,
    SubSup,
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
    Delim {
        beg: String,
        end: String,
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
    GroupChr {
        chr: &'static str,
        pos: &'static str,
        inner: Box<Expr>,
    },
    Nary {
        chr: &'static str,
        lim_loc: NaryLimLoc,
        sub: Option<Box<Expr>>,
        sup: Option<Box<Expr>>,
        body: Box<Expr>,
    },
    LimLow {
        base: Box<Expr>,
        lim: Box<Expr>,
    },
    LimUpp {
        base: Box<Expr>,
        lim: Box<Expr>,
    },
    Matrix {
        rows: Vec<Vec<Expr>>,
        default_align: &'static str,
        col_aligns: Vec<&'static str>,
    },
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
    !rest
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
}

fn is_nary_stop_command(s: &str) -> bool {
    for cmd in [
        "right", "end", "approx", "equiv", "neq", "ne", "leq", "le", "geq", "ge", "sim",
        "propto", "to", "rightarrow", "leftarrow", "leftrightarrow", "Rightarrow", "iff",
        "implies", "in", "notin", "subset", "subseteq",
    ] {
        if starts_with_command(s, cmd) {
            return true;
        }
    }
    false
}

/// Maximum recursion / nesting depth enforced across LaTeX math compilation and OMML extraction.
pub const MAX_OMML_DEPTH: usize = 128;

struct Parser<'a> {
    src: &'a str,
    pos: usize,
    depth: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            pos: 0,
            depth: 0,
        }
    }

    fn with_depth<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, OmmlError>,
    ) -> Result<T, OmmlError> {
        self.depth += 1;
        if self.depth > MAX_OMML_DEPTH {
            self.depth -= 1;
            return Err(OmmlError::NestingLimitExceeded);
        }
        let res = f(self);
        self.depth -= 1;
        res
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
        if stop_on_rbrace || stop_on_right {
            return self.with_depth(|p| p.parse_seq_inner(stop_on_rbrace, stop_on_right));
        }
        self.parse_seq_inner(stop_on_rbrace, stop_on_right)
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
            if stop_on_right && starts_with_command(self.rest(), "right") {
                break;
            }
            items.push(self.parse_scripted()?);
        }
        Ok(collapse_seq(items))
    }

    fn parse_seq_until_bracket(&mut self) -> Result<Expr, OmmlError> {
        self.with_depth(|p| p.parse_seq_until_bracket_inner())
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

    fn parse_nary_body(&mut self) -> Result<Expr, OmmlError> {
        self.with_depth(|p| p.parse_nary_body_inner())
    }

    fn parse_nary_body_inner(&mut self) -> Result<Expr, OmmlError> {
        let mut items = Vec::new();
        let mut paren_depth = 0usize;
        loop {
            self.skip_ws();
            let r = self.rest();
            if r.is_empty() {
                break;
            }
            if paren_depth == 0 {
                match self.peek() {
                    Some('}') | Some('&') | Some(',') | Some(';') => break,
                    Some(')') => break,
                    Some('+') | Some('-') | Some('=') | Some('<') | Some('>') => {
                        if !items.is_empty() {
                            break;
                        }
                    }
                    Some('\\') => {
                        if r.starts_with(r"\\") || is_nary_stop_command(r) {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            match self.peek() {
                Some('(') => {
                    paren_depth += 1;
                    items.push(self.parse_scripted()?);
                }
                Some(')') => {
                    paren_depth = paren_depth.saturating_sub(1);
                    items.push(self.parse_scripted()?);
                }
                _ => items.push(self.parse_scripted()?),
            }
        }
        Ok(collapse_seq(items))
    }

    fn parse_matrix_rows(&mut self, env_name: &str) -> Result<Vec<Vec<Expr>>, OmmlError> {
        self.with_depth(|p| p.parse_matrix_rows_inner(env_name))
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

        let max_cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        for row in &mut rows {
            while row.len() < max_cols {
                row.push(Expr::Seq(Vec::new()));
            }
        }
        Ok(rows)
    }

    fn parse_aligned_lines(&mut self, env_name: &str) -> Result<Vec<Expr>, OmmlError> {
        self.with_depth(|p| p.parse_aligned_lines_inner(env_name))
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

        Ok(lines)
    }

    fn parse_scripted(&mut self) -> Result<Expr, OmmlError> {
        let mut base = self.parse_atom()?;
        if matches!(
            base,
            Expr::Nary { .. } | Expr::LimLow { .. } | Expr::LimUpp { .. } | Expr::GroupChr { .. }
        ) {
            // Nary/Lim/Brace operators already consumed their _sub/^sup limits directly.
            return Ok(base);
        }

        let mut sub: Option<Expr> = None;
        let mut sup: Option<Expr> = None;

        loop {
            self.skip_ws();
            match self.peek() {
                Some('\'') if sup.is_none() && sub.is_none() => {
                    self.bump();
                    let mut primes = String::from("'");
                    while self.peek() == Some('\'') {
                        self.bump();
                        primes.push('\'');
                    }
                    base = Expr::Sup {
                        base: Box::new(base),
                        sup: Box::new(Expr::Run {
                            text: primes,
                            style: MathRunStyle::Plain,
                        }),
                    };
                }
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

        Ok(match (sub, sup) {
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
        })
    }

    fn parse_script_arg(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        if self.peek() == Some('{') {
            self.bump();
            self.parse_seq(true, false)
        } else {
            self.with_depth(|p| p.parse_atom())
        }
    }

    fn parse_group(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        if self.peek() != Some('{') {
            return self.with_depth(|p| p.parse_atom());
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
            Some('{') => self.parse_group(),
            Some('\\') => self.parse_command(),
            Some(ch) => {
                self.bump();
                let mapped = if ch == '-' { '−' } else { ch };
                let style = if mapped.is_ascii_digit()
                    || matches!(mapped, '+' | '−' | '=' | ',' | '.' | '(' | ')' | '[' | ']' | '|')
                {
                    MathRunStyle::Plain
                } else {
                    MathRunStyle::Italic
                };
                Ok(Expr::Run {
                    text: mapped.to_string(),
                    style,
                })
            }
            None => Err(OmmlError::UnexpectedEnd),
        }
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
            let escaped = self.bump().ok_or(OmmlError::UnexpectedEnd)?;
            let text = match escaped {
                ',' | ':' | ';' | ' ' => " ".to_string(),
                '!' => String::new(),
                '|' => "‖".to_string(),
                other => other.to_string(),
            };
            return Ok(Expr::Run {
                text,
                style: MathRunStyle::Plain,
            });
        }

        if let Some((chr, lim_loc)) = map_nary(cmd) {
            let (sub, sup) = self.parse_optional_sub_sup()?;
            let body = self.parse_nary_body()?;
            return Ok(Expr::Nary {
                chr,
                lim_loc,
                sub: sub.map(Box::new),
                sup: sup.map(Box::new),
                body: Box::new(body),
            });
        }

        if let Some(op_text) = map_limit_operator(cmd) {
            let (sub, sup) = self.parse_optional_sub_sup()?;
            let base = Expr::Run {
                text: op_text.to_string(),
                style: MathRunStyle::Plain,
            };
            return Ok(match (sub, sup) {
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
            });
        }

        match cmd {
            "frac" | "dfrac" | "tfrac" => {
                let num = self.parse_group()?;
                let den = self.parse_group()?;
                Ok(Expr::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                    no_bar: false,
                })
            }
            "binom" | "dbinom" | "tbinom" => {
                let num = self.parse_group()?;
                let den = self.parse_group()?;
                Ok(Expr::Delim {
                    beg: "(".to_string(),
                    end: ")".to_string(),
                    inner: Box::new(Expr::Frac {
                        num: Box::new(num),
                        den: Box::new(den),
                        no_bar: true,
                    }),
                })
            }
            "mathrm" | "operatorname" => {
                let inner = self.parse_group()?;
                Ok(apply_run_style(inner, MathRunStyle::Plain))
            }
            "text" | "textrm" | "mbox" => {
                let txt = self.read_brace_text()?;
                Ok(Expr::Run {
                    text: txt,
                    style: MathRunStyle::NormalText,
                })
            }
            "mathbf" => {
                let inner = self.parse_group()?;
                Ok(apply_run_style(inner, MathRunStyle::Bold))
            }
            "boldsymbol" | "bm" => {
                let inner = self.parse_group()?;
                Ok(apply_run_style(inner, MathRunStyle::BoldItalic))
            }
            "mathbb" => {
                let txt = self.read_brace_text()?;
                Ok(Expr::Run {
                    text: map_blackboard_bold(&txt),
                    style: MathRunStyle::Plain,
                })
            }
            "mathcal" => {
                let txt = self.read_brace_text()?;
                Ok(Expr::Run {
                    text: map_calligraphic(&txt),
                    style: MathRunStyle::Italic,
                })
            }
            "bar" | "overline" => Ok(Expr::Bar {
                pos: "top",
                inner: Box::new(self.parse_group()?),
            }),
            "underline" => Ok(Expr::Bar {
                pos: "bot",
                inner: Box::new(self.parse_group()?),
            }),
            "hat" | "widehat" => Ok(Expr::Acc {
                chr: "\u{0302}",
                inner: Box::new(self.parse_group()?),
            }),
            "vec" => Ok(Expr::Acc {
                chr: "\u{20D7}",
                inner: Box::new(self.parse_group()?),
            }),
            "tilde" | "widetilde" => Ok(Expr::Acc {
                chr: "\u{0303}",
                inner: Box::new(self.parse_group()?),
            }),
            "dot" => Ok(Expr::Acc {
                chr: "\u{0307}",
                inner: Box::new(self.parse_group()?),
            }),
            "ddot" => Ok(Expr::Acc {
                chr: "\u{0308}",
                inner: Box::new(self.parse_group()?),
            }),
            "underset" => {
                let lim = self.parse_group()?;
                let base = self.parse_group()?;
                Ok(Expr::LimLow {
                    base: Box::new(base),
                    lim: Box::new(lim),
                })
            }
            "overset" => {
                let lim = self.parse_group()?;
                let base = self.parse_group()?;
                Ok(Expr::LimUpp {
                    base: Box::new(base),
                    lim: Box::new(lim),
                })
            }
            "overbrace" => {
                let inner = self.parse_group()?;
                let (sub, sup) = self.parse_optional_sub_sup()?;
                let grp = Expr::GroupChr {
                    chr: "⏞",
                    pos: "top",
                    inner: Box::new(inner),
                };
                Ok(wrap_lim_low_upp(grp, sub, sup))
            }
            "underbrace" => {
                let inner = self.parse_group()?;
                let (sub, sup) = self.parse_optional_sub_sup()?;
                let grp = Expr::GroupChr {
                    chr: "⏟",
                    pos: "bot",
                    inner: Box::new(inner),
                };
                Ok(wrap_lim_low_upp(grp, sub, sup))
            }
            "xrightarrow" | "xleftarrow" => {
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
                    style: MathRunStyle::Plain,
                };
                Ok(wrap_lim_low_upp(arrow, sub, sup))
            }
            "sqrt" => {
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
            "left" => {
                let beg = self.read_delim()?;
                let inner = self.parse_seq(false, true)?;
                if !starts_with_command(self.rest(), "right") {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                self.pos += r"\right".len();
                let end = self.read_delim()?;
                Ok(Expr::Delim {
                    beg,
                    end,
                    inner: Box::new(inner),
                })
            }
            "begin" => {
                let env_raw = self.read_brace_text()?;
                let env = env_raw.trim();
                match env {
                    "aligned" | "align*" | "align" => {
                        let lines = self.parse_aligned_lines(env)?;
                        return Ok(Expr::EqArr { lines });
                    }
                    "array" => {
                        let spec = self.read_brace_text()?;
                        let col_aligns = parse_array_col_spec(&spec);
                        let rows = self.parse_matrix_rows(env)?;
                        return Ok(Expr::Matrix {
                            rows,
                            default_align: "center",
                            col_aligns,
                        });
                    }
                    _ => {}
                }
                let (delim, left_align) = match env {
                    "matrix" => (None, false),
                    "pmatrix" => (Some(("(".to_string(), ")".to_string())), false),
                    "bmatrix" => (Some(("[".to_string(), "]".to_string())), false),
                    "Bmatrix" => (Some(("{".to_string(), "}".to_string())), false),
                    "vmatrix" => (Some(("|".to_string(), "|".to_string())), false),
                    "Vmatrix" => (Some(("‖".to_string(), "‖".to_string())), false),
                    "cases" => (Some(("{".to_string(), String::new())), true),
                    other => return Err(OmmlError::UnsupportedCommand(format!("begin{{{other}}}"))),
                };
                let rows = self.parse_matrix_rows(env)?;
                let mat = Expr::Matrix {
                    rows,
                    default_align: if left_align { "left" } else { "center" },
                    col_aligns: Vec::new(),
                };
                Ok(match delim {
                    Some((beg, end)) => Expr::Delim {
                        beg,
                        end,
                        inner: Box::new(mat),
                    },
                    None => mat,
                })
            }
            _ => {
                let (sym, upright) =
                    map_symbol(cmd).ok_or_else(|| OmmlError::UnsupportedCommand(cmd.to_string()))?;
                Ok(Expr::Run {
                    text: sym.to_string(),
                    style: if upright {
                        MathRunStyle::Plain
                    } else {
                        MathRunStyle::Italic
                    },
                })
            }
        }
    }

    fn parse_optional_sub_sup(&mut self) -> Result<(Option<Expr>, Option<Expr>), OmmlError> {
        let mut sub = None;
        let mut sup = None;
        loop {
            self.skip_ws();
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
        Ok((sub, sup))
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
    if items.len() == 1 {
        items.into_iter().next().unwrap()
    } else {
        Expr::Seq(items)
    }
}

fn is_empty_expr(expr: &Expr) -> bool {
    match expr {
        Expr::Seq(items) => items.iter().all(is_empty_expr),
        Expr::Run { text, .. } => text.is_empty(),
        _ => false,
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

fn apply_run_style(expr: Expr, new_style: MathRunStyle) -> Expr {
    match expr {
        Expr::Run { text, .. } => Expr::Run {
            text,
            style: new_style,
        },
        Expr::Seq(items) => Expr::Seq(
            items
                .into_iter()
                .map(|x| apply_run_style(x, new_style))
                .collect(),
        ),
        Expr::Frac { num, den, no_bar } => Expr::Frac {
            num: Box::new(apply_run_style(*num, new_style)),
            den: Box::new(apply_run_style(*den, new_style)),
            no_bar,
        },
        Expr::Sup { base, sup } => Expr::Sup {
            base: Box::new(apply_run_style(*base, new_style)),
            sup: Box::new(apply_run_style(*sup, new_style)),
        },
        Expr::Sub { base, sub } => Expr::Sub {
            base: Box::new(apply_run_style(*base, new_style)),
            sub: Box::new(apply_run_style(*sub, new_style)),
        },
        Expr::SubSup { base, sub, sup } => Expr::SubSup {
            base: Box::new(apply_run_style(*base, new_style)),
            sub: Box::new(apply_run_style(*sub, new_style)),
            sup: Box::new(apply_run_style(*sup, new_style)),
        },
        Expr::Delim { beg, end, inner } => Expr::Delim {
            beg,
            end,
            inner: Box::new(apply_run_style(*inner, new_style)),
        },
        Expr::Bar { pos, inner } => Expr::Bar {
            pos,
            inner: Box::new(apply_run_style(*inner, new_style)),
        },
        Expr::Acc { chr, inner } => Expr::Acc {
            chr,
            inner: Box::new(apply_run_style(*inner, new_style)),
        },
        Expr::Rad { deg, inner } => Expr::Rad {
            deg: deg.map(|d| Box::new(apply_run_style(*d, new_style))),
            inner: Box::new(apply_run_style(*inner, new_style)),
        },
        Expr::GroupChr { chr, pos, inner } => Expr::GroupChr {
            chr,
            pos,
            inner: Box::new(apply_run_style(*inner, new_style)),
        },
        Expr::Nary {
            chr,
            lim_loc,
            sub,
            sup,
            body,
        } => Expr::Nary {
            chr,
            lim_loc,
            sub: sub.map(|s| Box::new(apply_run_style(*s, new_style))),
            sup: sup.map(|p| Box::new(apply_run_style(*p, new_style))),
            body: Box::new(apply_run_style(*body, new_style)),
        },
        Expr::LimLow { base, lim } => Expr::LimLow {
            base: Box::new(apply_run_style(*base, new_style)),
            lim: Box::new(apply_run_style(*lim, new_style)),
        },
        Expr::LimUpp { base, lim } => Expr::LimUpp {
            base: Box::new(apply_run_style(*base, new_style)),
            lim: Box::new(apply_run_style(*lim, new_style)),
        },
        Expr::Matrix {
            rows,
            default_align,
            col_aligns,
        } => Expr::Matrix {
            rows: rows
                .into_iter()
                .map(|r| {
                    r.into_iter()
                        .map(|c| apply_run_style(c, new_style))
                        .collect()
                })
                .collect(),
            default_align,
            col_aligns,
        },
        Expr::EqArr { lines } => Expr::EqArr {
            lines: lines
                .into_iter()
                .map(|l| apply_run_style(l, new_style))
                .collect(),
        },
        Expr::Aln => Expr::Aln,
    }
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
        "ldots" => ("…", true),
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
    match expr {
        Expr::Seq(items) => {
            // Merge adjacent runs with matching style for cleaner OMML.
            let mut out = String::new();
            let mut acc_text = String::new();
            let mut acc_style: Option<MathRunStyle> = None;
            let mut pending_aln = false;

            let flush = |out: &mut String,
                         text: &mut String,
                         st: &mut Option<MathRunStyle>,
                         aln: &mut bool| {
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
                    out.push_str(&format!(
                        "<m:r><m:rPr><m:aln/></m:rPr>{R_FONTS}<m:t/></m:r>"
                    ));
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
                                flush(&mut out, &mut acc_text, &mut acc_style, &mut pending_aln);
                                acc_text.push_str(text);
                                acc_style = Some(*style);
                            }
                        } else {
                            acc_text.push_str(text);
                            acc_style = Some(*style);
                        }
                    }
                    Expr::Aln => {
                        flush(&mut out, &mut acc_text, &mut acc_style, &mut pending_aln);
                        flush_empty_aln(&mut out, &mut pending_aln);
                        pending_aln = true;
                    }
                    other => {
                        flush(&mut out, &mut acc_text, &mut acc_style, &mut pending_aln);
                        flush_empty_aln(&mut out, &mut pending_aln);
                        out.push_str(&emit_expr(other));
                    }
                }
            }
            flush(&mut out, &mut acc_text, &mut acc_style, &mut pending_aln);
            flush_empty_aln(&mut out, &mut pending_aln);
            out
        }
        Expr::Run { text, style } => {
            if text.is_empty() {
                String::new()
            } else {
                emit_run_styled(text, *style)
            }
        }
        Expr::Frac { num, den, no_bar } => {
            let fpr = if *no_bar {
                format!(r#"<m:fPr><m:type m:val="noBar"/>{CTRL_PR}</m:fPr>"#)
            } else {
                format!("<m:fPr>{CTRL_PR}</m:fPr>")
            };
            format!(
                "<m:f>{fpr}<m:num>{}</m:num><m:den>{}</m:den></m:f>",
                emit_expr(num),
                emit_expr(den)
            )
        }
        Expr::Sup { base, sup } => format!(
            "<m:sSup><m:sSupPr>{CTRL_PR}</m:sSupPr><m:e>{}</m:e><m:sup>{}</m:sup></m:sSup>",
            emit_expr(base),
            emit_expr(sup)
        ),
        Expr::Sub { base, sub } => format!(
            "<m:sSub><m:sSubPr>{CTRL_PR}</m:sSubPr><m:e>{}</m:e><m:sub>{}</m:sub></m:sSub>",
            emit_expr(base),
            emit_expr(sub)
        ),
        Expr::SubSup { base, sub, sup } => format!(
            "<m:sSubSup><m:sSubSupPr>{CTRL_PR}</m:sSubSupPr><m:e>{}</m:e><m:sub>{}</m:sub><m:sup>{}</m:sup></m:sSubSup>",
            emit_expr(base),
            emit_expr(sub),
            emit_expr(sup)
        ),
        Expr::Delim { beg, end, inner } => {
            let b = escape_xml_attr(beg);
            let e = escape_xml_attr(end);
            format!(
                r#"<m:d><m:dPr><m:begChr m:val="{b}"/><m:endChr m:val="{e}"/>{CTRL_PR}</m:dPr><m:e>{}</m:e></m:d>"#,
                emit_expr(inner)
            )
        }
        Expr::Bar { pos, inner } => format!(
            r#"<m:bar><m:barPr><m:pos m:val="{pos}"/>{CTRL_PR}</m:barPr><m:e>{}</m:e></m:bar>"#,
            emit_expr(inner)
        ),
        Expr::Acc { chr, inner } => {
            let esc_chr = escape_xml_attr(chr);
            format!(
                r#"<m:acc><m:accPr><m:chr m:val="{esc_chr}"/>{CTRL_PR}</m:accPr><m:e>{}</m:e></m:acc>"#,
                emit_expr(inner)
            )
        }
        Expr::Rad { deg, inner } => match deg {
            Some(d) => format!(
                r#"<m:rad><m:radPr><m:degHide m:val="0"/>{CTRL_PR}</m:radPr><m:deg>{}</m:deg><m:e>{}</m:e></m:rad>"#,
                emit_expr(d),
                emit_expr(inner)
            ),
            None => format!(
                r#"<m:rad><m:radPr><m:degHide m:val="1"/>{CTRL_PR}</m:radPr><m:deg/><m:e>{}</m:e></m:rad>"#,
                emit_expr(inner)
            ),
        },
        Expr::GroupChr { chr, pos, inner } => {
            let esc_chr = escape_xml_attr(chr);
            format!(
                r#"<m:groupChr><m:groupChrPr><m:chr m:val="{esc_chr}"/><m:pos m:val="{pos}"/>{CTRL_PR}</m:groupChrPr><m:e>{}</m:e></m:groupChr>"#,
                emit_expr(inner)
            )
        }
        Expr::Nary {
            chr,
            lim_loc,
            sub,
            sup,
            body,
        } => {
            let loc = match lim_loc {
                NaryLimLoc::UndOvr => "undOvr",
                NaryLimLoc::SubSup => "subSup",
            };
            let sub_hide = if sub.is_none() {
                r#"<m:subHide m:val="1"/>"#
            } else {
                ""
            };
            let sup_hide = if sup.is_none() {
                r#"<m:supHide m:val="1"/>"#
            } else {
                ""
            };
            let sub_xml = match sub {
                Some(s) => format!("<m:sub>{}</m:sub>", emit_expr(s)),
                None => "<m:sub/>".to_string(),
            };
            let sup_xml = match sup {
                Some(p) => format!("<m:sup>{}</m:sup>", emit_expr(p)),
                None => "<m:sup/>".to_string(),
            };
            format!(
                r#"<m:nary><m:naryPr><m:chr m:val="{}"/><m:limLoc m:val="{loc}"/>{sub_hide}{sup_hide}{CTRL_PR}</m:naryPr>{sub_xml}{sup_xml}<m:e>{}</m:e></m:nary>"#,
                escape_xml_attr(chr),
                emit_expr(body)
            )
        }
        Expr::LimLow { base, lim } => format!(
            "<m:limLow><m:limLowPr>{CTRL_PR}</m:limLowPr><m:e>{}</m:e><m:lim>{}</m:lim></m:limLow>",
            emit_expr(base),
            emit_expr(lim)
        ),
        Expr::LimUpp { base, lim } => format!(
            "<m:limUpp><m:limUppPr>{CTRL_PR}</m:limUppPr><m:e>{}</m:e><m:lim>{}</m:lim></m:limUpp>",
            emit_expr(base),
            emit_expr(lim)
        ),
        Expr::Matrix {
            rows,
            default_align,
            col_aligns,
        } => {
            let col_count = rows
                .iter()
                .map(|r| r.len())
                .max()
                .unwrap_or(0)
                .max(col_aligns.len())
                .max(1);
            let mut mcs_xml = String::new();
            if col_aligns.is_empty() {
                mcs_xml.push_str(&format!(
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
                        mcs_xml.push_str(&format!(
                            r#"<m:mc><m:mcPr><m:count m:val="{cur_count}"/><m:mcJc m:val="{cur_jc}"/></m:mcPr></m:mc>"#
                        ));
                        cur_jc = jc;
                        cur_count = 1;
                    }
                }
                mcs_xml.push_str(&format!(
                    r#"<m:mc><m:mcPr><m:count m:val="{cur_count}"/><m:mcJc m:val="{cur_jc}"/></m:mcPr></m:mc>"#
                ));
            }
            let mut mr_xml = String::new();
            for row in rows {
                mr_xml.push_str("<m:mr>");
                for cell in row {
                    mr_xml.push_str("<m:e>");
                    mr_xml.push_str(&emit_expr(cell));
                    mr_xml.push_str("</m:e>");
                }
                mr_xml.push_str("</m:mr>");
            }
            format!(
                r#"<m:m><m:mPr><m:plcHide m:val="1"/><m:mcs>{mcs_xml}</m:mcs>{CTRL_PR}</m:mPr>{mr_xml}</m:m>"#
            )
        }
        Expr::EqArr { lines } => {
            let mut e_xml = String::new();
            for line in lines {
                e_xml.push_str("<m:e>");
                e_xml.push_str(&emit_expr(line));
                e_xml.push_str("</m:e>");
            }
            format!("<m:eqArr><m:eqArrPr>{CTRL_PR}</m:eqArrPr>{e_xml}</m:eqArr>")
        }
        Expr::Aln => format!("<m:r><m:rPr><m:aln/></m:rPr>{R_FONTS}<m:t/></m:r>"),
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
    if let Some(hash_idx) = trimmed.rfind("#(") {
        if trimmed.ends_with(')') {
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
    let inner_xml = emit_expr(&expr);

    if let Some(num) = eq_num {
        let num_run = emit_run_styled(num, MathRunStyle::Plain);
        let hash_run = emit_run_styled("#", MathRunStyle::Italic);
        Ok(format!(
            r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/>{CTRL_PR}</m:eqArrPr><m:e>{inner_xml}{hash_run}<m:d><m:dPr>{CTRL_PR}</m:dPr><m:e>{num_run}</m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#
        ))
    } else if display {
        Ok(format!(
            "<m:oMathPara><m:oMath>{inner_xml}</m:oMath></m:oMathPara>"
        ))
    } else {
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
            assert!(xml.contains(&format!(r#"<m:chr m:val="{chr}"/>"#)), "{latex} => {xml}");
            assert!(lint_omml(&xml).is_empty());
        }
    }

    #[test]
    fn compiles_matrices_and_piecewise_cases() {
        let pmat = compile_latex_to_omml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true).unwrap();
        assert!(pmat.contains(r#"<m:begChr m:val="("/>"#));
        assert!(pmat.contains(r#"<m:endChr m:val=")"/>"#));
        assert!(pmat.contains(r#"<m:count m:val="2"/>"#));
        assert!(pmat.contains("<m:mr>"));
        assert!(lint_omml(&pmat).is_empty());

        let bmat = compile_latex_to_omml(r"\begin{bmatrix} 1 & 0 \\ 0 & 1 \end{bmatrix}", false).unwrap();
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

        let asym = compile_latex_to_omml(r"\left. \frac{df}{dx} \right|_{x=0} + \left\lVert u \right\rVert", false).unwrap();
        assert!(asym.contains(r#"<m:begChr m:val=""/>"#));
        assert!(asym.contains(r#"<m:endChr m:val="|"/>"#));
        assert!(asym.contains(r#"<m:begChr m:val="‖"/>"#));
        assert!(asym.contains(r#"<m:endChr m:val="‖"/>"#));

        let alpha = compile_latex_to_omml(r"\mathbb{R} + \mathcal{L} + \mathbf{A} + \boldsymbol{\beta}", false).unwrap();
        assert!(alpha.contains("ℝ"));
        assert!(alpha.contains("ℒ"));
        assert!(alpha.contains(r#"<m:sty m:val="b"/>"#));
        assert!(alpha.contains(r#"<m:sty m:val="bi"/>"#));
        assert!(lint_omml(&alpha).is_empty());
    }

    #[test]
    fn compiles_aligned_array_overbrace_xrightarrow_binom_and_recursive_styles() {
        let aligned = compile_latex_to_omml(
            r"\begin{aligned} a &= b + 1 \\ c &= d \end{aligned}",
            true,
        )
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
}
