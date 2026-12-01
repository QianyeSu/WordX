use wordx_span::{ByteSpan, InsWrapperInfo, escape_xml_attr};

/// Rewrites `w:id="..."` in an existing `<w:ins ...>` opening tag to `new_id` so
/// splitting an existing insertion never produces duplicate revision IDs.
pub fn reopen_ins_tag_with_id(open_tag: &str, new_id: u64) -> String {
    if let Some(pos) = open_tag.find("w:id=") {
        let after = &open_tag[pos + "w:id=".len()..];
        let quote = after.chars().next();
        if let Some(q) = quote.filter(|c| *c == '"' || *c == '\'') {
            if let Some(end_rel) = after[1..].find(q) {
                let id_end = pos + "w:id=".len() + 1 + end_rel + 1;
                let mut out = String::with_capacity(open_tag.len() + 8);
                out.push_str(&open_tag[..pos]);
                out.push_str(&format!(r#"w:id="{new_id}""#));
                out.push_str(&open_tag[id_end..]);
                return out;
            }
        }
    }
    if let Some(gt) = open_tag.rfind('>') {
        let mut out = String::with_capacity(open_tag.len() + 16);
        out.push_str(&open_tag[..gt]);
        out.push_str(&format!(r#" w:id="{new_id}">"#));
        return out;
    }
    open_tag.to_string()
}

/// Collapses empty `<w:ins ...></w:ins>` wrappers when a split edit lands right
/// at the start or end boundary of an enclosing `<w:ins>`.
pub fn finalize_split_ins_patch(
    ins: Option<&InsWrapperInfo>,
    mut start: usize,
    mut end: usize,
    xml: &mut String,
    trailing_reopen_tag: Option<&str>,
) -> ByteSpan {
    if let Some(ins) = ins {
        if start == ins.ins_span.start + ins.open_tag.len() && xml.starts_with("</w:ins>") {
            xml.drain(.."</w:ins>".len());
            start = ins.ins_span.start;
        }
        if let Some(reopen) = trailing_reopen_tag {
            if end + "</w:ins>".len() == ins.ins_span.end && xml.ends_with(reopen) {
                let new_len = xml.len() - reopen.len();
                xml.truncate(new_len);
                end = ins.ins_span.end;
            }
        }
    }
    ByteSpan { start, end }
}

/// Builds Track Changes `<w:ins>` and `<w:del>` wrappers with explicit author,
/// ISO-8601 timestamp, and monotonically increasing `w:id`.
#[derive(Debug, Clone)]
pub struct TrackChangeBuilder {
    pub author: String,
    pub date_iso: String,
    next_id: u64,
}

impl TrackChangeBuilder {
    pub fn new(
        author: impl Into<String>,
        date_iso: impl Into<String>,
        max_existing_id: u64,
    ) -> Self {
        Self {
            author: author.into(),
            date_iso: date_iso.into(),
            next_id: max_existing_id + 1,
        }
    }

    pub fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Wraps `<w:r>` runs inside `<w:ins ...>`. Rejects direct `<m:oMath>` children
    /// because WordprocessingML expects `<m:oMath>` as direct child of `<w:p>`.
    pub fn wrap_insertion(&mut self, runs_xml: &str) -> Result<String, crate::ReviewError> {
        if runs_xml.contains("<m:oMath") {
            return Err(crate::ReviewError::IllegalMathInRevision);
        }
        let id = self.alloc_id();
        let author = escape_xml_attr(&self.author);
        let date = escape_xml_attr(&self.date_iso);
        Ok(format!(
            r#"<w:ins w:id="{id}" w:author="{author}" w:date="{date}">{runs_xml}</w:ins>"#
        ))
    }

    /// Wraps `<w:r>` runs (which should contain `<w:delText>`) inside `<w:del ...>`.
    pub fn wrap_deletion(&mut self, runs_xml: &str) -> Result<String, crate::ReviewError> {
        if runs_xml.contains("<m:oMath") {
            return Err(crate::ReviewError::IllegalMathInRevision);
        }
        let id = self.alloc_id();
        let author = escape_xml_attr(&self.author);
        let date = escape_xml_attr(&self.date_iso);
        Ok(format!(
            r#"<w:del w:id="{id}" w:author="{author}" w:date="{date}">{runs_xml}</w:del>"#
        ))
    }
}
