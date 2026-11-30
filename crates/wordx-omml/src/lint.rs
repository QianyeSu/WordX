use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

/// Issue detected inside an OMML math fragment.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OmmlIssue {
    pub code: String,
    pub message: String,
    pub snippet: String,
}

/// Checks an OMML XML fragment for slash-degraded fractions (`/` inside `<m:t>`).
pub fn lint_omml(omml_xml: &str) -> Vec<OmmlIssue> {
    let mut issues = Vec::new();
    let mut reader = Reader::from_str(omml_xml);
    reader.config_mut().trim_text(false);
    let mut in_mt = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) | Err(_) => break,
            Ok(Event::Start(ref e)) if e.name().as_ref() == b"m:t" => {
                in_mt = true;
            }
            Ok(Event::End(ref e)) if e.name().as_ref() == b"m:t" => {
                in_mt = false;
            }
            Ok(Event::Text(ref e)) if in_mt => {
                if let Ok(t) = e.unescape() {
                    if t.contains('/') {
                        issues.push(OmmlIssue {
                            code: "OMML001".to_string(),
                            message: "slash '/' found inside <m:t>; use stacked <m:f> fraction instead".to_string(),
                            snippet: t.into_owned(),
                        });
                    }
                }
            }
            _ => {}
        }
    }

    issues
}
