use wordx_span::escape_xml_attr;

/// Builds Track Changes `<w:ins>` and `<w:del>` wrappers with explicit author,
/// ISO-8601 timestamp, and monotonically increasing `w:id`.
#[derive(Debug, Clone)]
pub struct TrackChangeBuilder {
    pub author: String,
    pub date_iso: String,
    next_id: u64,
}

impl TrackChangeBuilder {
    pub fn new(author: impl Into<String>, date_iso: impl Into<String>, max_existing_id: u64) -> Self {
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
