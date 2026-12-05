pub mod compile;
pub mod extract;
pub mod lint;

use thiserror::Error;

pub use compile::{MAX_OMML_DEPTH, compile_latex_to_omml, strip_outer_math_delimiters};
pub use extract::{extract_readable_math, try_extract_readable_math};
pub use lint::{
    MathFormatOptions, MathFormatReport, OmmlIssue, lint_omml, normalize_omml_xml,
    normalize_omml_xml_in_spans,
};

#[derive(Debug, Error)]
pub enum OmmlError {
    #[error("empty math expression")]
    EmptyInput,
    #[error("unclosed '{{' group in LaTeX expression")]
    UnclosedBrace,
    #[error("unclosed '\\left...\\right' delimiter in LaTeX expression")]
    UnclosedDelimiter,
    #[error("unexpected end of LaTeX expression")]
    UnexpectedEnd,
    #[error("unsupported LaTeX command '\\{0}'")]
    UnsupportedCommand(String),
    #[error("OMML nesting depth exceeds maximum limit of {MAX_OMML_DEPTH}")]
    NestingLimitExceeded,
    #[error("OMML XML parse error: {0}")]
    XmlParse(String),
    #[error(transparent)]
    Span(#[from] wordx_span::SpanError),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_and_extracts_flux_and_super_subscripts() {
        let term = compile_latex_to_omml(r"x^2", false).unwrap();
        assert!(term.contains("<m:sSup>"));
        assert!(lint_omml(&term).is_empty());
        assert_eq!(extract_readable_math(&term), "x^2");

        let alpha = compile_latex_to_omml(r"\alpha^{\mathrm{max}}", false).unwrap();
        assert!(alpha.contains("α"));
        assert!(alpha.contains(r#"<m:sty m:val="p"/>"#));
        assert!(lint_omml(&alpha).is_empty());
        assert_eq!(extract_readable_math(&alpha), r"α^{\mathrm{max}}");
    }

    #[test]
    fn compiles_stacked_fraction_with_adaptive_parens_and_zero_slashes() {
        let xml = compile_latex_to_omml(
            r"\left(\frac{\sigma_{15\mathrm{d}}}{\sigma_{1\mathrm{d}}}\right)^2",
            false,
        )
        .unwrap();
        assert!(xml.contains("<m:d>"));
        assert!(xml.contains("<m:f>"));
        assert!(xml.contains("<m:sSup>"));
        assert!(lint_omml(&xml).is_empty());
        let back = extract_readable_math(&xml);
        assert!(back.contains(r"\frac"));
        assert!(back.contains(r"\left("));
    }

    #[test]
    fn compiles_nature_numbered_display_equation() {
        let xml = compile_latex_to_omml(
            r"F_S = R_{\mathrm{TOA}} - \frac{\partial E_A}{\partial t} #(1)",
            true,
        )
        .unwrap();
        assert!(xml.starts_with("<m:oMathPara><m:oMath><m:eqArr>"));
        assert!(xml.contains(r#"<m:maxDist m:val="1"/>"#));
        assert!(xml.contains("<m:t>#</m:t>"));
        assert!(lint_omml(&xml).is_empty());
    }

    #[test]
    fn flags_slash_inside_omml_text() {
        let bad = r#"<m:oMath><m:r><m:t>dE/dt</m:t></m:r></m:oMath>"#;
        let issues = lint_omml(bad);
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "OMML001");
    }
}
