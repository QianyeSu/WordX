use wordx_span::escape_xml_text;

use crate::OmmlError;

const CTRL_PR: &str = r#"<m:ctrlPr><w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr></m:ctrlPr>"#;
const R_FONTS: &str = r#"<w:rPr><w:rFonts w:ascii="Cambria Math" w:hAnsi="Cambria Math"/></w:rPr>"#;

#[derive(Debug, Clone)]
enum Expr {
    Seq(Vec<Expr>),
    Run { text: String, upright: bool },
    Frac { num: Box<Expr>, den: Box<Expr> },
    Sup { base: Box<Expr>, sup: Box<Expr> },
    Sub { base: Box<Expr>, sub: Box<Expr> },
    SubSup { base: Box<Expr>, sub: Box<Expr>, sup: Box<Expr> },
    Delim { beg: char, end: char, inner: Box<Expr> },
    Bar(Box<Expr>),
    Hat(Box<Expr>),
    Sqrt(Box<Expr>),
}

struct Parser<'a> {
    src: &'a str,
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self { src, pos: 0 }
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
            if stop_on_right && self.rest().starts_with(r"\right") {
                break;
            }
            items.push(self.parse_scripted()?);
        }
        Ok(if items.len() == 1 {
            items.into_iter().next().unwrap()
        } else {
            Expr::Seq(items)
        })
    }

    fn parse_scripted(&mut self) -> Result<Expr, OmmlError> {
        let mut base = self.parse_atom()?;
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
                            upright: true,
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
            self.parse_atom()
        }
    }

    fn parse_group(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        if self.peek() != Some('{') {
            return self.parse_atom();
        }
        self.bump();
        self.parse_seq(true, false)
    }

    fn parse_atom(&mut self) -> Result<Expr, OmmlError> {
        self.skip_ws();
        match self.peek() {
            Some('{') => self.parse_group(),
            Some('\\') => self.parse_command(),
            Some(ch) => {
                self.bump();
                let mapped = if ch == '-' { '−' } else { ch };
                let upright = mapped.is_ascii_digit()
                    || matches!(mapped, '+' | '−' | '=' | ',' | '.' | '(' | ')' | '[' | ']' | '|');
                Ok(Expr::Run {
                    text: mapped.to_string(),
                    upright,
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
            return Ok(Expr::Run {
                text: escaped.to_string(),
                upright: true,
            });
        }

        match cmd {
            "frac" => {
                let num = self.parse_group()?;
                let den = self.parse_group()?;
                Ok(Expr::Frac {
                    num: Box::new(num),
                    den: Box::new(den),
                })
            }
            "mathrm" | "text" | "textrm" => {
                let inner = self.parse_group()?;
                Ok(force_upright(inner))
            }
            "mathbf" => {
                let inner = self.parse_group()?;
                Ok(force_upright(inner))
            }
            "bar" => Ok(Expr::Bar(Box::new(self.parse_group()?))),
            "hat" => Ok(Expr::Hat(Box::new(self.parse_group()?))),
            "sqrt" => Ok(Expr::Sqrt(Box::new(self.parse_group()?))),
            "left" => {
                self.skip_ws();
                let beg = self.read_delim()?;
                let inner = self.parse_seq(false, true)?;
                if !self.rest().starts_with(r"\right") {
                    return Err(OmmlError::UnclosedDelimiter);
                }
                self.pos += r"\right".len();
                self.skip_ws();
                let end = self.read_delim()?;
                Ok(Expr::Delim {
                    beg,
                    end,
                    inner: Box::new(inner),
                })
            }
            _ => {
                let (sym, upright) = map_symbol(cmd).ok_or_else(|| OmmlError::UnsupportedCommand(cmd.to_string()))?;
                Ok(Expr::Run {
                    text: sym.to_string(),
                    upright,
                })
            }
        }
    }

    fn read_delim(&mut self) -> Result<char, OmmlError> {
        self.skip_ws();
        let ch = self.bump().ok_or(OmmlError::UnclosedDelimiter)?;
        if ch == '\\' {
            let next = self.bump().ok_or(OmmlError::UnclosedDelimiter)?;
            Ok(next)
        } else {
            Ok(ch)
        }
    }
}

fn force_upright(expr: Expr) -> Expr {
    match expr {
        Expr::Run { text, .. } => Expr::Run {
            text,
            upright: true,
        },
        Expr::Seq(items) => Expr::Seq(items.into_iter().map(force_upright).collect()),
        other => other,
    }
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
        "theta" => ("θ", false),
        "iota" => ("ι", false),
        "kappa" => ("κ", false),
        "lambda" => ("λ", false),
        "mu" => ("μ", false),
        "nu" => ("ν", false),
        "xi" => ("ξ", false),
        "pi" => ("π", false),
        "rho" => ("ρ", false),
        "sigma" => ("σ", false),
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
        "pm" => ("±", true),
        "mp" => ("∓", true),
        "approx" => ("≈", true),
        "equiv" => ("≡", true),
        "neq" | "ne" => ("≠", true),
        "leq" | "le" => ("≤", true),
        "geq" | "ge" => ("≥", true),
        "sim" => ("∼", true),
        "propto" => ("∝", true),
        "infty" => ("∞", true),
        "to" | "rightarrow" => ("→", true),
        "quad" => (" ", true),
        _ => return None,
    })
}

fn emit_expr(expr: &Expr) -> String {
    match expr {
        Expr::Seq(items) => {
            // Merge adjacent runs with matching upright flag for cleaner OMML.
            let mut out = String::new();
            let mut acc_text = String::new();
            let mut acc_upright: Option<bool> = None;

            let flush = |out: &mut String, text: &mut String, up: &mut Option<bool>| {
                if !text.is_empty() {
                    out.push_str(&emit_run(text, up.unwrap_or(false)));
                    text.clear();
                    *up = None;
                }
            };

            for item in items {
                match item {
                    Expr::Run { text, upright } => {
                        if let Some(u) = acc_upright {
                            if u == *upright {
                                acc_text.push_str(text);
                            } else {
                                flush(&mut out, &mut acc_text, &mut acc_upright);
                                acc_text.push_str(text);
                                acc_upright = Some(*upright);
                            }
                        } else {
                            acc_text.push_str(text);
                            acc_upright = Some(*upright);
                        }
                    }
                    other => {
                        flush(&mut out, &mut acc_text, &mut acc_upright);
                        out.push_str(&emit_expr(other));
                    }
                }
            }
            flush(&mut out, &mut acc_text, &mut acc_upright);
            out
        }
        Expr::Run { text, upright } => emit_run(text, *upright),
        Expr::Frac { num, den } => format!(
            "<m:f><m:fPr>{CTRL_PR}</m:fPr><m:num>{}</m:num><m:den>{}</m:den></m:f>",
            emit_expr(num),
            emit_expr(den)
        ),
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
            let b = escape_xml_text(&beg.to_string());
            let e = escape_xml_text(&end.to_string());
            format!(
                r#"<m:d><m:dPr><m:begChr m:val="{b}"/><m:endChr m:val="{e}"/>{CTRL_PR}</m:dPr><m:e>{}</m:e></m:d>"#,
                emit_expr(inner)
            )
        }
        Expr::Bar(inner) => format!(
            r#"<m:bar><m:barPr><m:pos m:val="top"/>{CTRL_PR}</m:barPr><m:e>{}</m:e></m:bar>"#,
            emit_expr(inner)
        ),
        Expr::Hat(inner) => format!(
            r#"<m:acc><m:accPr><m:chr m:val="&#x302;"/>{CTRL_PR}</m:accPr><m:e>{}</m:e></m:acc>"#,
            emit_expr(inner)
        ),
        Expr::Sqrt(inner) => format!(
            r#"<m:rad><m:radPr><m:degHide m:val="1"/>{CTRL_PR}</m:radPr><m:deg/><m:e>{}</m:e></m:rad>"#,
            emit_expr(inner)
        ),
    }
}

fn emit_run(text: &str, upright: bool) -> String {
    let sty = if upright {
        r#"<m:rPr><m:sty m:val="p"/></m:rPr>"#
    } else {
        ""
    };
    let space_attr = if text.starts_with(char::is_whitespace) || text.ends_with(char::is_whitespace)
    {
        r#" xml:space="preserve""#
    } else {
        ""
    };
    format!(
        "<m:r>{sty}{R_FONTS}<m:t{space_attr}>{}</m:t></m:r>",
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
            if !eq_body.is_empty() && !num.is_empty() && num.chars().all(|c| c.is_ascii_alphanumeric() || c == '.') {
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
        let num_run = emit_run(num, true);
        let hash_run = emit_run("#", false);
        Ok(format!(
            r#"<m:oMathPara><m:oMath><m:eqArr><m:eqArrPr><m:maxDist m:val="1"/>{CTRL_PR}</m:eqArrPr><m:e>{inner_xml}{hash_run}<m:d><m:dPr>{CTRL_PR}</m:dPr><m:e>{num_run}</m:e></m:d></m:e></m:eqArr></m:oMath></m:oMathPara>"#
        ))
    } else if display {
        Ok(format!("<m:oMathPara><m:oMath>{inner_xml}</m:oMath></m:oMathPara>"))
    } else {
        Ok(format!("<m:oMath>{inner_xml}</m:oMath>"))
    }
}
