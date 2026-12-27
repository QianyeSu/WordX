use std::borrow::Cow;
use std::collections::BTreeSet;

use wordx_span::{DocumentIndex, ParagraphSpan};

use crate::ReviewError;
use crate::edit::{ParaSelector, resolve_paragraph};
use crate::format::ParaScope;
use crate::stats::{
    extract_inline_outline_lvl_override, infer_heading_level_from_name, parse_styles_meta,
    resolve_section_para_range,
};
use crate::styles::{list_styles, resolve_style_id};

/// Composable paragraph scope filter used across CLI and MCP commands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScopeQuery {
    /// Paragraph selectors (`"p3"`, `"p1..p5"`, `"p1-p5"`, `"p1,p3,p5"`, `"id:HEX"`, `"bm:NAME"`).
    pub paras: Vec<String>,
    /// Heading substring matched case-insensitively to bound paragraphs to a section.
    pub section: Option<String>,
    /// Paragraph style ID or display name (resolved via `styles::resolve_style_id` when `styles.xml` is present).
    pub style: Option<String>,
    /// Substring that paragraph final text must contain.
    pub contains: Option<String>,
    /// Restrict selection to non-heading, non-table body paragraphs.
    pub body_only: bool,
    /// Restrict selection to heading paragraphs.
    pub headings_only: bool,
    /// Restrict selection to paragraphs inside tables.
    pub tables_only: bool,
}

impl ScopeQuery {
    /// Returns `true` when no scope filters are set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paras.is_empty()
            && self.section.is_none()
            && self.style.is_none()
            && self.contains.is_none()
            && !self.body_only
            && !self.headings_only
            && !self.tables_only
    }

    /// Parses numeric paragraph selectors and inclusive ranges (`p3`, `P3`, `p1..p5`, `..p5`,
    /// `p3..`, `p1-p5`, `p1,p3,p5`) into sorted, deduplicated 0-based paragraph indices.
    pub fn parse_para_specs(
        specs: &[String],
        total_paras: usize,
    ) -> Result<Vec<usize>, ReviewError> {
        let mut indices = BTreeSet::new();
        for raw in specs {
            let clean = raw.trim();
            if clean.is_empty() {
                return Err(ReviewError::Edit(
                    "invalid --para '' (expected pN, pA,pB, pA-pB, pA..pB, id:HEX, or bm:NAME)"
                        .to_string(),
                ));
            }
            for part in clean.split(',') {
                let tok = part.trim();
                if tok.is_empty() {
                    return Err(ReviewError::Edit(format!(
                        "invalid empty selector in --para '{raw}'"
                    )));
                }
                parse_numeric_or_range_token(tok, total_paras, &mut indices)?;
            }
        }
        Ok(indices.into_iter().collect())
    }

    /// Resolves all active filters in document order and returns sorted, deduplicated paragraph indices.
    pub fn resolve(
        &self,
        doc_xml: &str,
        styles_xml: Option<&str>,
        index: &DocumentIndex,
    ) -> Result<Vec<usize>, ReviewError> {
        let total = index.paragraphs.len();

        let mut candidates: BTreeSet<usize> = if self.paras.is_empty() {
            (0..total).collect()
        } else {
            let mut parsed = BTreeSet::new();
            for raw in &self.paras {
                let clean = raw.trim();
                if clean.is_empty() {
                    return Err(ReviewError::Edit(
                        "invalid --para '' (expected pN, pA,pB, pA-pB, pA..pB, id:HEX, or bm:NAME)"
                            .to_string(),
                    ));
                }
                for part in clean.split(',') {
                    let tok = part.trim();
                    if tok.is_empty() {
                        return Err(ReviewError::Edit(format!(
                            "invalid empty selector in --para '{raw}'"
                        )));
                    }
                    if tok.starts_with("id:") || tok.starts_with("bm:") {
                        let sel = ParaSelector::from_args(Some(tok), None)?;
                        let p = resolve_paragraph(index, &sel)?;
                        parsed.insert(p.index);
                    } else {
                        parse_numeric_or_range_token(tok, total, &mut parsed)?;
                    }
                }
            }
            parsed
        };

        if let Some(sec_raw) = &self.section {
            let sec = sec_raw.trim();
            if sec.is_empty() {
                return Err(ReviewError::Edit(
                    "section filter cannot be empty".to_string(),
                ));
            }
            let (s_start, s_end_inc, _span) =
                resolve_section_para_range(doc_xml, styles_xml, index, sec)?;
            candidates.retain(|&i| i >= s_start && i <= s_end_inc);
        }

        if let Some(style_raw) = &self.style {
            let req = style_raw.trim();
            if req.is_empty() {
                return Err(ReviewError::Edit(
                    "style filter cannot be empty".to_string(),
                ));
            }
            let resolved_id = styles_xml.and_then(|s| resolve_style_id(s, req));
            let default_para_style = styles_xml
                .and_then(|s| {
                    list_styles(s)
                        .ok()
                        .and_then(|all| {
                            all.into_iter()
                                .find(|st| st.is_default && st.style_type == "paragraph")
                                .map(|st| st.style_id)
                        })
                        .or_else(|| resolve_style_id(s, "Normal"))
                })
                .unwrap_or_else(|| "Normal".to_string());
            let norm_implicit_normal = |s: &str| -> Cow<'_, str> {
                let t = s.trim();
                if t.eq_ignore_ascii_case("normal") || t == "正文" {
                    Cow::Borrowed("normal")
                } else {
                    Cow::Owned(t.to_ascii_lowercase())
                }
            };
            candidates.retain(|&i| {
                let eff_style = index.paragraphs[i]
                    .style
                    .as_deref()
                    .unwrap_or(default_para_style.as_str());
                if let Some(target_id) = resolved_id.as_deref() {
                    eff_style == target_id
                } else if styles_xml.is_none() {
                    norm_implicit_normal(eff_style) == norm_implicit_normal(req)
                } else {
                    eff_style.eq_ignore_ascii_case(req)
                }
            });
        }

        if let Some(needle) = &self.contains {
            if needle.is_empty() {
                return Err(ReviewError::Edit(
                    "contains filter cannot be empty".to_string(),
                ));
            }
            candidates.retain(|&i| index.paragraphs[i].final_text.contains(needle.as_str()));
        }

        if self.body_only || self.headings_only || self.tables_only {
            let styles_meta = styles_xml.map(parse_styles_meta).unwrap_or_default();
            let is_heading = |p: &ParagraphSpan| -> bool {
                match extract_inline_outline_lvl_override(p.span.slice(doc_xml)) {
                    Some(Some(_)) => true,
                    Some(None) => false,
                    None => p.style.as_deref().is_some_and(|st| {
                        styles_meta.heading_levels.contains_key(st)
                            || (!styles_meta.demoted_styles.contains(st)
                                && infer_heading_level_from_name(st).is_some())
                    }),
                }
            };
            candidates.retain(|&i| {
                let p = &index.paragraphs[i];
                if self.tables_only && !p.in_table {
                    return false;
                }
                if self.headings_only && !is_heading(p) {
                    return false;
                }
                if self.body_only && (p.in_table || is_heading(p)) {
                    return false;
                }
                true
            });
        }

        Ok(candidates.into_iter().collect())
    }

    /// Converts a non-empty [`ScopeQuery`] into a [`ParaScope::List`] of resolved indices,
    /// or `Ok(None)` when [`ScopeQuery::is_empty`] is `true`.
    pub fn to_para_scope(
        &self,
        doc_xml: &str,
        styles_xml: Option<&str>,
        index: &DocumentIndex,
    ) -> Result<Option<ParaScope>, ReviewError> {
        if self.is_empty() {
            return Ok(None);
        }
        let indices = self.resolve(doc_xml, styles_xml, index)?;
        Ok(Some(ParaScope::List(
            indices.into_iter().map(ParaSelector::Index).collect(),
        )))
    }
}

fn parse_single_para_idx(raw: &str, context_tok: &str) -> Result<usize, ReviewError> {
    let t = raw.trim();
    let num = t
        .strip_prefix('p')
        .or_else(|| t.strip_prefix('P'))
        .unwrap_or(t);
    num.parse::<usize>().map_err(|_| {
        ReviewError::Edit(format!(
            "invalid paragraph range '{context_tok}' (expected p0..p10 or p0-p10)"
        ))
    })
}

fn parse_numeric_or_range_token(
    tok: &str,
    total_paras: usize,
    out: &mut BTreeSet<usize>,
) -> Result<(), ReviewError> {
    if let Some((a, b)) = tok.split_once("..") {
        if a.trim().is_empty() && b.trim().is_empty() {
            return Err(ReviewError::Edit(format!(
                "invalid range '{tok}' (expected p0..p10 or p0-p10)"
            )));
        }
        let start = if a.trim().is_empty() {
            0
        } else {
            parse_single_para_idx(a, tok)?
        };
        let end_excl = if b.trim().is_empty() {
            total_paras
        } else {
            let end_incl = parse_single_para_idx(b, tok)?;
            if end_incl < start {
                return Err(ReviewError::Edit(format!(
                    "invalid range '{tok}' (start {start} > end {end_incl}; expected p0..p10 or p0-p10)"
                )));
            }
            end_incl.saturating_add(1).min(total_paras)
        };
        if start >= total_paras || start >= end_excl {
            return Err(ReviewError::Edit(format!(
                "paragraph range '{tok}' out of range (0..{total_paras})"
            )));
        }
        for i in start..end_excl {
            out.insert(i);
        }
        return Ok(());
    }

    if let Some((a, b)) = tok.split_once('-') {
        if a.trim().is_empty() || b.trim().is_empty() {
            return Err(ReviewError::Edit(format!(
                "invalid range '{tok}' (expected p0..p10 or p0-p10)"
            )));
        }
        let start = parse_single_para_idx(a, tok)?;
        let end_incl = parse_single_para_idx(b, tok)?;
        if end_incl < start {
            return Err(ReviewError::Edit(format!(
                "invalid range '{tok}' (start {start} > end {end_incl}; expected p0..p10 or p0-p10)"
            )));
        }
        let end_excl = end_incl.saturating_add(1).min(total_paras);
        if start >= total_paras || start >= end_excl {
            return Err(ReviewError::Edit(format!(
                "paragraph range '{tok}' out of range (0..{total_paras})"
            )));
        }
        for i in start..end_excl {
            out.insert(i);
        }
        return Ok(());
    }

    let trimmed = tok.trim();
    let num = trimmed
        .strip_prefix('p')
        .or_else(|| trimmed.strip_prefix('P'))
        .unwrap_or(trimmed);
    let idx = num.parse::<usize>().map_err(|_| {
        ReviewError::Edit(format!(
            "invalid paragraph selector '{tok}' (expected pN, pA-pB, pA..pB, id:HEX, or bm:NAME)"
        ))
    })?;
    if idx >= total_paras {
        return Err(ReviewError::Edit(format!(
            "paragraph index p{idx} out of range (0..{total_paras})"
        )));
    }
    out.insert(idx);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::resolve_scope;

    const SAMPLE_STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:style w:type="paragraph" w:styleId="Heading1">
    <w:name w:val="heading 1"/>
    <w:pPr><w:outlineLvl w:val="0"/></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Heading2">
    <w:name w:val="heading 2"/>
    <w:pPr><w:outlineLvl w:val="1"/></w:pPr>
  </w:style>
  <w:style w:type="paragraph" w:styleId="Normal">
    <w:name w:val="Normal"/>
  </w:style>
</w:styles>"#;

    const SAMPLE_DOC: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"
            xmlns:w14="http://schemas.microsoft.com/office/word/2010/wordml">
  <w:body>
    <w:p w14:paraId="11110001"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>1. Introduction</w:t></w:r></w:p>
    <w:p w14:paraId="11110002"><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Intro body alpha</w:t></w:r></w:p>
    <w:p w14:paraId="11110003"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>2. Methods</w:t></w:r></w:p>
    <w:p w14:paraId="11110004"><w:bookmarkStart w:id="1" w:name="bm_sample"/><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Method prose beta</w:t></w:r><w:bookmarkEnd w:id="1"/></w:p>
    <w:tbl><w:tr><w:tc><w:p w14:paraId="11110005"><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Table cell beta</w:t></w:r></w:p></w:tc></w:tr></w:tbl>
    <w:p w14:paraId="11110006"><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>3. Results</w:t></w:r></w:p>
    <w:p w14:paraId="11110007"><w:pPr><w:pStyle w:val="Normal"/></w:pPr><w:r><w:t>Results final text</w:t></w:r></w:p>
  </w:body>
</w:document>"#;

    #[test]
    fn parse_para_specs_handles_single_ranges_lists_and_errors() {
        assert_eq!(
            ScopeQuery::parse_para_specs(&["p3".into()], 10).unwrap(),
            vec![3]
        );
        assert_eq!(
            ScopeQuery::parse_para_specs(&["P1..p4".into(), "p2,p6".into()], 10).unwrap(),
            vec![1, 2, 3, 4, 6]
        );
        assert_eq!(
            ScopeQuery::parse_para_specs(&["p1-p3".into(), "..p0".into()], 10).unwrap(),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            ScopeQuery::parse_para_specs(&["p7..".into()], 10).unwrap(),
            vec![7, 8, 9]
        );
        for bad in ["", "..", "-1", "p10-", "-p10", "p5-p2", "p1..foo", "p99"] {
            assert!(
                ScopeQuery::parse_para_specs(&[bad.into()], 10).is_err(),
                "expected error for '{bad}'"
            );
        }
    }

    #[test]
    fn scope_query_resolves_section_style_contains_and_structural_filters() {
        let index = DocumentIndex::parse(SAMPLE_DOC).unwrap();

        let empty = ScopeQuery::default();
        assert!(empty.is_empty());
        assert_eq!(
            empty
                .resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![0, 1, 2, 3, 4, 5, 6]
        );
        assert!(
            empty
                .to_para_scope(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap()
                .is_none()
        );

        let sec = ScopeQuery {
            section: Some("methods".into()),
            ..Default::default()
        };
        assert_eq!(
            sec.resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![2, 3, 4]
        );

        let sec_body = ScopeQuery {
            section: Some("methods".into()),
            body_only: true,
            ..Default::default()
        };
        assert_eq!(
            sec_body
                .resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![3]
        );

        let headings = ScopeQuery {
            headings_only: true,
            ..Default::default()
        };
        assert_eq!(
            headings
                .resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![0, 2, 5]
        );

        let tables = ScopeQuery {
            tables_only: true,
            ..Default::default()
        };
        assert_eq!(
            tables
                .resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![4]
        );

        let style_and_contains = ScopeQuery {
            style: Some("正文".into()),
            contains: Some("beta".into()),
            ..Default::default()
        };
        assert_eq!(
            style_and_contains
                .resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![3, 4]
        );

        let id_and_bm = ScopeQuery {
            paras: vec!["id:11110002,bm:bm_sample".into()],
            ..Default::default()
        };
        assert_eq!(
            id_and_bm
                .resolve(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
                .unwrap(),
            vec![1, 3]
        );

        let para_scope = sec_body
            .to_para_scope(SAMPLE_DOC, Some(SAMPLE_STYLES), &index)
            .unwrap()
            .expect("non-empty scope");
        assert_eq!(resolve_scope(&index, &para_scope).unwrap(), vec![3]);
    }
}
