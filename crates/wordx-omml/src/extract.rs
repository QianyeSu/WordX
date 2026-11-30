use quick_xml::Reader;
use quick_xml::events::Event;

#[derive(Debug, Clone)]
enum Node {
    Elem {
        name: String,
        attrs: Vec<(String, String)>,
        children: Vec<Node>,
    },
    Text(String),
}

fn parse_nodes(xml: &str) -> Result<Vec<Node>, String> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<(String, Vec<(String, String)>, Vec<Node>)> = Vec::new();
    let mut roots = Vec::new();

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let attrs = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                            String::from_utf8_lossy(&a.value).into_owned(),
                        )
                    })
                    .collect();
                stack.push((name, attrs, Vec::new()));
            }
            Ok(Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                let attrs = e
                    .attributes()
                    .flatten()
                    .map(|a| {
                        (
                            String::from_utf8_lossy(a.key.as_ref()).into_owned(),
                            String::from_utf8_lossy(&a.value).into_owned(),
                        )
                    })
                    .collect();
                let node = Node::Elem {
                    name,
                    attrs,
                    children: Vec::new(),
                };
                if let Some(parent) = stack.last_mut() {
                    parent.2.push(node);
                } else {
                    roots.push(node);
                }
            }
            Ok(Event::Text(e)) => {
                let txt = e
                    .unescape()
                    .map_err(|err| err.to_string())?
                    .into_owned();
                if let Some(parent) = stack.last_mut() {
                    parent.2.push(Node::Text(txt));
                }
            }
            Ok(Event::End(_)) => {
                if let Some((name, attrs, children)) = stack.pop() {
                    let node = Node::Elem {
                        name,
                        attrs,
                        children,
                    };
                    if let Some(parent) = stack.last_mut() {
                        parent.2.push(node);
                    } else {
                        roots.push(node);
                    }
                }
            }
            Ok(_) => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(roots)
}

fn find_child<'a>(node: &'a Node, target: &str) -> Option<&'a Node> {
    if let Node::Elem { children, .. } = node {
        children.iter().find(|c| matches!(c, Node::Elem { name, .. } if name == target))
    } else {
        None
    }
}

fn render_children(node: &Node) -> String {
    if let Node::Elem { children, .. } = node {
        children.iter().map(render_node).collect::<Vec<_>>().join("")
    } else {
        String::new()
    }
}

fn attr_val<'a>(node: &'a Node, key: &str) -> Option<&'a str> {
    if let Node::Elem { attrs, .. } = node {
        attrs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    } else {
        None
    }
}

fn wrap_braces(s: &str) -> String {
    if s.chars().count() == 1 && !s.contains('\\') && !s.contains('^') && !s.contains('_') {
        s.to_string()
    } else {
        format!("{{{s}}}")
    }
}

fn render_node(node: &Node) -> String {
    match node {
        Node::Text(t) => t.clone(),
        Node::Elem { name, children, .. } => match name.as_str() {
            "m:oMathPara" | "m:oMath" | "m:e" | "m:num" | "m:den" | "m:sub" | "m:sup" => {
                children.iter().map(render_node).collect::<Vec<_>>().join("")
            }
            "m:r" => {
                let mut text = String::new();
                for c in children {
                    if let Node::Elem { name: cn, .. } = c {
                        if cn == "m:t" {
                            text.push_str(&render_children(c));
                        }
                    }
                }
                text
            }
            "m:t" => render_children(node),
            "m:f" => {
                let num = find_child(node, "m:num")
                    .map(render_node)
                    .unwrap_or_default();
                let den = find_child(node, "m:den")
                    .map(render_node)
                    .unwrap_or_default();
                format!(r"\frac{{{num}}}{{{den}}}")
            }
            "m:sSup" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let sup = find_child(node, "m:sup").map(render_node).unwrap_or_default();
                if sup == "'" {
                    format!("{base}'")
                } else {
                    format!("{base}^{}", wrap_braces(&sup))
                }
            }
            "m:sSub" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let sub = find_child(node, "m:sub").map(render_node).unwrap_or_default();
                format!("{base}_{}", wrap_braces(&sub))
            }
            "m:sSubSup" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let sub = find_child(node, "m:sub").map(render_node).unwrap_or_default();
                let sup = find_child(node, "m:sup").map(render_node).unwrap_or_default();
                format!("{base}_{}^{}", wrap_braces(&sub), wrap_braces(&sup))
            }
            "m:d" => {
                let dpr = find_child(node, "m:dPr");
                let beg = dpr
                    .and_then(|p| find_child(p, "m:begChr"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("(");
                let end = dpr
                    .and_then(|p| find_child(p, "m:endChr"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or(")");
                let inner: Vec<String> = children
                    .iter()
                    .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
                    .map(render_node)
                    .collect();
                let body = inner.join(",");
                format!(r"\left{beg}{body}\right{end}")
            }
            "m:bar" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                format!(r"\bar{{{base}}}")
            }
            "m:acc" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                format!(r"\hat{{{base}}}")
            }
            "m:rad" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                format!(r"\sqrt{{{base}}}")
            }
            "m:eqArr" => {
                let lines: Vec<String> = children
                    .iter()
                    .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
                    .map(render_node)
                    .collect();
                lines.join(" ; ")
            }
            "m:rPr" | "m:sSupPr" | "m:sSubPr" | "m:sSubSupPr" | "m:fPr" | "m:dPr"
            | "m:eqArrPr" | "m:ctrlPr" | "w:rPr" | "m:oMathParaPr" => String::new(),
            _ => children.iter().map(render_node).collect::<Vec<_>>().join(""),
        },
    }
}

/// Converts an `<m:oMath>` or `<m:oMathPara>` XML fragment into a concise
/// LaTeX-style string suitable for AI agent reading.
pub fn extract_readable_math(omml_xml: &str) -> String {
    match parse_nodes(omml_xml) {
        Ok(roots) => roots
            .iter()
            .map(render_node)
            .collect::<Vec<_>>()
            .join("")
            .trim()
            .to_string(),
        Err(_) => String::new(),
    }
}
