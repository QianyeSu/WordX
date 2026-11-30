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
        children
            .iter()
            .find(|c| matches!(c, Node::Elem { name, .. } if name == target))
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

fn render_matrix_rows(matrix_node: &Node) -> String {
    let Node::Elem { children, .. } = matrix_node else {
        return String::new();
    };
    let rows: Vec<String> = children
        .iter()
        .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:mr"))
        .map(|mr| {
            if let Node::Elem { children: cells, .. } = mr {
                cells
                    .iter()
                    .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
                    .map(render_node)
                    .collect::<Vec<_>>()
                    .join(" & ")
            } else {
                String::new()
            }
        })
        .collect();
    rows.join(r" \\ ")
}

fn format_limit_base(base: &str) -> String {
    match base.trim() {
        "lim" => r"\lim".to_string(),
        "max" => r"\max".to_string(),
        "min" => r"\min".to_string(),
        "sup" => r"\sup".to_string(),
        "inf" => r"\inf".to_string(),
        "lim sup" => r"\limsup".to_string(),
        "lim inf" => r"\liminf".to_string(),
        "arg max" => r"\argmax".to_string(),
        "arg min" => r"\argmin".to_string(),
        other => other.to_string(),
    }
}

fn render_node(node: &Node) -> String {
    match node {
        Node::Text(t) => t.clone(),
        Node::Elem { name, children, .. } => match name.as_str() {
            "m:oMathPara" | "m:oMath" | "m:e" | "m:num" | "m:den" | "m:sub" | "m:sup"
            | "m:deg" | "m:lim" => children.iter().map(render_node).collect::<Vec<_>>().join(""),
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

                let e_children: Vec<&Node> = children
                    .iter()
                    .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
                    .collect();
                if e_children.len() == 1 {
                    if let Node::Elem {
                        children: inner_nodes,
                        ..
                    } = e_children[0]
                    {
                        let non_empty: Vec<&Node> = inner_nodes
                            .iter()
                            .filter(|n| !matches!(n, Node::Text(t) if t.is_empty()))
                            .collect();
                        if non_empty.len() == 1
                            && matches!(non_empty[0], Node::Elem { name, .. } if name == "m:m")
                        {
                            let env = match (beg, end) {
                                ("(", ")") => Some("pmatrix"),
                                ("[", "]") => Some("bmatrix"),
                                ("{", "}") => Some("Bmatrix"),
                                ("|", "|") => Some("vmatrix"),
                                ("‖", "‖") => Some("Vmatrix"),
                                ("{", "") => Some("cases"),
                                _ => None,
                            };
                            if let Some(env_name) = env {
                                let mat_body = render_matrix_rows(non_empty[0]);
                                return format!(
                                    r"\begin{{{env_name}}} {mat_body} \end{{{env_name}}}"
                                );
                            }
                        }
                    }
                }

                let inner: Vec<String> = e_children.into_iter().map(render_node).collect();
                let body = inner.join(",");
                let beg_disp = if beg.is_empty() { "." } else { beg };
                let end_disp = if end.is_empty() { "." } else { end };
                format!(r"\left{beg_disp}{body}\right{end_disp}")
            }
            "m:m" => {
                let mat_body = render_matrix_rows(node);
                format!(r"\begin{{matrix}} {mat_body} \end{{matrix}}")
            }
            "m:nary" => {
                let npr = find_child(node, "m:naryPr");
                let chr = npr
                    .and_then(|p| find_child(p, "m:chr"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("∫");
                let cmd = match chr {
                    "∑" => r"\sum",
                    "∏" => r"\prod",
                    "∫" => r"\int",
                    "∬" => r"\iint",
                    "∭" => r"\iiint",
                    "∮" => r"\oint",
                    "⋃" => r"\bigcup",
                    "⋂" => r"\bigcap",
                    other => other,
                };
                let sub_hidden = npr
                    .and_then(|p| find_child(p, "m:subHide"))
                    .and_then(|c| attr_val(c, "m:val"))
                    == Some("1");
                let sup_hidden = npr
                    .and_then(|p| find_child(p, "m:supHide"))
                    .and_then(|c| attr_val(c, "m:val"))
                    == Some("1");
                let sub = if sub_hidden {
                    String::new()
                } else {
                    find_child(node, "m:sub").map(render_node).unwrap_or_default()
                };
                let sup = if sup_hidden {
                    String::new()
                } else {
                    find_child(node, "m:sup").map(render_node).unwrap_or_default()
                };
                let body = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let mut out = cmd.to_string();
                if !sub.is_empty() {
                    out.push('_');
                    out.push_str(&wrap_braces(&sub));
                }
                if !sup.is_empty() {
                    out.push('^');
                    out.push_str(&wrap_braces(&sup));
                }
                if !body.is_empty() {
                    out.push(' ');
                    out.push_str(&body);
                }
                out
            }
            "m:limLow" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let lim = find_child(node, "m:lim")
                    .map(render_node)
                    .unwrap_or_default();
                format!("{}_{}", format_limit_base(&base), wrap_braces(&lim))
            }
            "m:limUpp" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let lim = find_child(node, "m:lim")
                    .map(render_node)
                    .unwrap_or_default();
                format!("{}^{}", format_limit_base(&base), wrap_braces(&lim))
            }
            "m:bar" => {
                let pos = find_child(node, "m:barPr")
                    .and_then(|p| find_child(p, "m:pos"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("top");
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                if pos == "bot" {
                    format!(r"\underline{{{base}}}")
                } else {
                    format!(r"\bar{{{base}}}")
                }
            }
            "m:acc" => {
                let chr = find_child(node, "m:accPr")
                    .and_then(|p| find_child(p, "m:chr"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("\u{0302}");
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let cmd = match chr {
                    "\u{20D7}" => r"\vec",
                    "\u{0303}" | "~" => r"\tilde",
                    "\u{0307}" => r"\dot",
                    "\u{0308}" => r"\ddot",
                    _ => r"\hat",
                };
                format!("{cmd}{{{base}}}")
            }
            "m:rad" => {
                let deg_hide = find_child(node, "m:radPr")
                    .and_then(|p| find_child(p, "m:degHide"))
                    .and_then(|c| attr_val(c, "m:val"))
                    == Some("1");
                let deg = if deg_hide {
                    String::new()
                } else {
                    find_child(node, "m:deg")
                        .map(render_node)
                        .unwrap_or_default()
                };
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                if deg.trim().is_empty() {
                    format!(r"\sqrt{{{base}}}")
                } else {
                    format!(r"\sqrt[{deg}]{{{base}}}")
                }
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
            | "m:eqArrPr" | "m:ctrlPr" | "w:rPr" | "m:oMathParaPr" | "m:naryPr"
            | "m:limLowPr" | "m:limUppPr" | "m:mPr" | "m:accPr" | "m:barPr"
            | "m:radPr" => String::new(),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile_latex_to_omml;

    #[test]
    fn extracts_nary_matrices_cases_limits_accents_and_nth_roots() {
        let sum = compile_latex_to_omml(r"\sum_{i=1}^{N} x_i", false).unwrap();
        assert_eq!(extract_readable_math(&sum), r"\sum_{i=1}^{N} x_i");

        let int = compile_latex_to_omml(r"\int_0^1 f(x)\,dx", true).unwrap();
        let int_s = extract_readable_math(&int);
        assert!(int_s.starts_with(r"\int_0^1 "), "got: {int_s}");
        assert!(int_s.contains("f(x)"));

        let mat = compile_latex_to_omml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true).unwrap();
        assert_eq!(
            extract_readable_math(&mat),
            r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}"
        );

        let cases = compile_latex_to_omml(r"\begin{cases} x^2 & x>0 \\ 0 & x\le 0 \end{cases}", true).unwrap();
        let cases_s = extract_readable_math(&cases);
        assert!(cases_s.starts_with(r"\begin{cases}") && cases_s.ends_with(r"\end{cases}"), "got: {cases_s}");

        let lim = compile_latex_to_omml(r"\lim_{x\to 0} f(x)", false).unwrap();
        assert_eq!(extract_readable_math(&lim), r"\lim_{x→0}f(x)");

        let acc = compile_latex_to_omml(r"\vec{v} + \tilde{y} + \dot{x} + \ddot{x}", false).unwrap();
        assert_eq!(
            extract_readable_math(&acc),
            r"\vec{v}+\tilde{y}+\dot{x}+\ddot{x}"
        );

        let rad = compile_latex_to_omml(r"\sqrt[3]{x+1}", false).unwrap();
        assert_eq!(extract_readable_math(&rad), r"\sqrt[3]{x+1}");

        let asym = compile_latex_to_omml(r"\left. f(x) \right|_0^1", false).unwrap();
        let asym_s = extract_readable_math(&asym);
        assert!(asym_s.starts_with(r"\left.f(x)\right|"), "got: {asym_s}");
    }
}
