use quick_xml::Reader;
use quick_xml::events::Event;
use serde::{Deserialize, Serialize};

use crate::ReviewError;

/// A single reviewer comment parsed from `word/comments.xml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentItem {
    pub id: String,
    pub author: String,
    pub date: String,
    pub initials: String,
    pub text: String,
}

/// Parses `word/comments.xml` into structured comments.
pub fn parse_comments(comments_xml: &str) -> Result<Vec<CommentItem>, ReviewError> {
    let mut reader = Reader::from_str(comments_xml);
    reader.config_mut().trim_text(false);

    let mut out = Vec::new();
    let mut current: Option<CommentItem> = None;
    let mut in_text = false;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(ref e)) => {
                let qname = e.name();
                match qname.as_ref() {
                    b"w:comment" => {
                        let mut item = CommentItem {
                            id: String::new(),
                            author: String::new(),
                            date: String::new(),
                            initials: String::new(),
                            text: String::new(),
                        };
                        for attr in e.attributes().flatten() {
                            let k = attr.key.as_ref();
                            let v = String::from_utf8_lossy(&attr.value).into_owned();
                            match k {
                                b"w:id" => item.id = v,
                                b"w:author" => item.author = v,
                                b"w:date" => item.date = v,
                                b"w:initials" => item.initials = v,
                                _ => {}
                            }
                        }
                        current = Some(item);
                    }
                    b"w:t" => in_text = true,
                    b"w:p" => {
                        if let Some(c) = current.as_mut() {
                            if !c.text.is_empty() && !c.text.ends_with('\n') {
                                c.text.push('\n');
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(ref e)) => {
                if matches!(e.name().as_ref(), b"w:br" | b"w:cr") {
                    if let Some(c) = current.as_mut() {
                        c.text.push('\n');
                    }
                }
            }
            Ok(Event::Text(ref e)) if in_text => {
                if let Some(c) = current.as_mut() {
                    if let Ok(t) = e.unescape() {
                        c.text.push_str(&t);
                    }
                }
            }
            Ok(Event::End(ref e)) => match e.name().as_ref() {
                b"w:t" => in_text = false,
                b"w:comment" => {
                    if let Some(mut item) = current.take() {
                        item.text = item.text.trim().to_string();
                        out.push(item);
                    }
                }
                _ => {}
            },
            Err(e) => return Err(ReviewError::Xml(e.to_string())),
            _ => {}
        }
    }

    Ok(out)
}
