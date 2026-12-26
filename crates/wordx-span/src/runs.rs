use crate::style::RunStyle;

/// Escapes special XML text characters (`&`, `<`, `>`).
pub fn escape_xml_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Escapes XML attribute values (`&`, `<`, `>`, `"`, `'`, `\r`, `\n`, `\t`).
pub fn escape_xml_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\r' => out.push_str("&#xD;"),
            '\n' => out.push_str("&#xA;"),
            '\t' => out.push_str("&#x9;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Safe WordprocessingML `<w:r>` builder that enforces explicit `<w:rPr>`
/// styling and automatically attaches `xml:space="preserve"` on boundary spaces.
#[derive(Debug, Clone)]
pub struct RunBuilder {
    pub text: String,
    pub font: String,
    pub east_asia_font: Option<String>,
    pub size_half_pt: u16,
    pub color: Option<String>,
    pub bold: bool,
    pub italic: bool,
    pub small_caps: bool,
    pub superscript: bool,
    pub subscript: bool,
    pub highlight: Option<String>,
}

impl Default for RunBuilder {
    fn default() -> Self {
        Self {
            text: String::new(),
            font: "Times New Roman".to_string(),
            east_asia_font: Some("宋体".to_string()),
            size_half_pt: 24,
            color: None,
            bold: false,
            italic: false,
            small_caps: false,
            superscript: false,
            subscript: false,
            highlight: None,
        }
    }
}

impl RunBuilder {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    pub fn from_style(text: impl Into<String>, style: &RunStyle) -> Self {
        Self {
            text: text.into(),
            font: style.font.clone(),
            east_asia_font: style.east_asia_font.clone(),
            size_half_pt: style.size_half_pt,
            color: style.color.clone(),
            bold: false,
            italic: false,
            small_caps: false,
            superscript: false,
            subscript: false,
            highlight: None,
        }
    }

    pub fn bold(mut self, val: bool) -> Self {
        self.bold = val;
        self
    }

    pub fn italic(mut self, val: bool) -> Self {
        self.italic = val;
        self
    }

    pub fn small_caps(mut self, val: bool) -> Self {
        self.small_caps = val;
        self
    }

    pub fn superscript(mut self, val: bool) -> Self {
        self.superscript = val;
        // Avoid EastAsia font fallback on superscript minus signs (U+2212).
        if val {
            self.subscript = false;
            self.east_asia_font = None;
        }
        self
    }

    pub fn subscript(mut self, val: bool) -> Self {
        self.subscript = val;
        if val {
            self.superscript = false;
            self.east_asia_font = None;
        }
        self
    }

    pub fn size_pt(mut self, pt: u16) -> Self {
        self.size_half_pt = pt * 2;
        self
    }

    pub fn color(mut self, hex: impl Into<String>) -> Self {
        self.color = Some(hex.into());
        self
    }

    pub fn highlight(mut self, color: impl Into<String>) -> Self {
        self.highlight = Some(color.into());
        self
    }

    /// Builds the `<w:rPr>...</w:rPr>` portion without `<w:r>` or `<w:t>`.
    pub fn build_rpr_xml(&self) -> String {
        let font = escape_xml_attr(&self.font);
        let ea = self
            .east_asia_font
            .as_ref()
            .map(|f| format!(r#" w:eastAsia="{}""#, escape_xml_attr(f)))
            .unwrap_or_default();
        let b_tag = if self.bold { "<w:b/><w:bCs/>" } else { "" };
        let i_tag = if self.italic { "<w:i/><w:iCs/>" } else { "" };
        let sc_tag = if self.small_caps {
            "<w:smallCaps/>"
        } else {
            ""
        };
        let color_tag = self
            .color
            .as_ref()
            .map(|c| format!(r#"<w:color w:val="{}"/>"#, escape_xml_attr(c)))
            .unwrap_or_default();
        let hl_tag = self
            .highlight
            .as_ref()
            .map(|c| format!(r#"<w:highlight w:val="{}"/>"#, escape_xml_attr(c)))
            .unwrap_or_default();
        let vert_tag = if self.superscript {
            r#"<w:vertAlign w:val="superscript"/>"#
        } else if self.subscript {
            r#"<w:vertAlign w:val="subscript"/>"#
        } else {
            ""
        };

        format!(
            r#"<w:rPr><w:rFonts w:ascii="{font}"{ea} w:hAnsi="{font}" w:cs="{font}"/>{b_tag}{i_tag}{sc_tag}{color_tag}<w:sz w:val="{sz}"/><w:szCs w:val="{sz}"/>{hl_tag}{vert_tag}</w:rPr>"#,
            sz = self.size_half_pt
        )
    }

    pub fn build_xml(&self) -> String {
        let rpr = self.build_rpr_xml();
        let space_attr = space_preserve_attr(&self.text);
        let escaped = escape_xml_text(&self.text);
        format!("<w:r>{rpr}<w:t{space_attr}>{escaped}</w:t></w:r>")
    }
}

/// Returns ` xml:space="preserve"` whenever `text` has leading/trailing whitespace
/// or consecutive spaces.
pub fn space_preserve_attr(text: &str) -> &'static str {
    if text.starts_with(char::is_whitespace)
        || text.ends_with(char::is_whitespace)
        || text.contains("  ")
    {
        r#" xml:space="preserve""#
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn run_builder_emits_small_caps_in_ooxml_rpr_order() {
        let xml = RunBuilder::new("Nocase")
            .bold(true)
            .italic(true)
            .small_caps(true)
            .build_xml();
        assert!(xml.contains("<w:b/><w:bCs/><w:i/><w:iCs/><w:smallCaps/><w:sz"));

        let plain = RunBuilder::new("Plain").small_caps(false).build_xml();
        assert!(!plain.contains("<w:smallCaps/>"));
    }

    #[test]
    fn run_builder_emits_highlight_after_sz_and_sz_cs_in_ct_rpr_order() {
        let xml = RunBuilder::new("Highlighted")
            .color("FF0000")
            .size_pt(12)
            .highlight("yellow")
            .superscript(true)
            .build_xml();
        let color_pos = xml.find("<w:color ").unwrap();
        let sz_pos = xml.find("<w:sz ").unwrap();
        let sz_cs_pos = xml.find("<w:szCs ").unwrap();
        let hl_pos = xml.find(r#"<w:highlight w:val="yellow"/>"#).unwrap();
        let vert_pos = xml.find(r#"<w:vertAlign w:val="superscript"/>"#).unwrap();
        assert!(
            color_pos < sz_pos && sz_pos < sz_cs_pos && sz_cs_pos < hl_pos && hl_pos < vert_pos
        );
    }

    #[test]
    fn issue_424_escape_xml_attr_and_vert_align_mutual_exclusion() {
        let escaped = escape_xml_attr("O'Brien & <tag>\r\n\t\"q\"");
        assert_eq!(
            escaped,
            "O&apos;Brien &amp; &lt;tag&gt;&#xD;&#xA;&#x9;&quot;q&quot;"
        );

        let sub_wins = RunBuilder::new("x").superscript(true).subscript(true);
        assert!(!sub_wins.superscript);
        assert!(sub_wins.subscript);
        let sub_xml = sub_wins.build_xml();
        assert!(sub_xml.contains(r#"<w:vertAlign w:val="subscript"/>"#));
        assert!(!sub_xml.contains("superscript"));

        let sup_wins = RunBuilder::new("y").subscript(true).superscript(true);
        assert!(sup_wins.superscript);
        assert!(!sup_wins.subscript);
        let sup_xml = sup_wins.build_xml();
        assert!(sup_xml.contains(r#"<w:vertAlign w:val="superscript"/>"#));
        assert!(!sup_xml.contains("subscript"));
    }
}
