use quick_xml::Reader;
use quick_xml::events::Event;

use crate::{MAX_OMML_DEPTH, OmmlError};

#[derive(Debug, Clone)]
enum Node {
    Elem {
        name: String,
        attrs: Vec<(String, String)>,
        children: Vec<Node>,
    },
    Text(String),
}

fn is_nor_attr_enabled(e: &quick_xml::events::BytesStart<'_>) -> bool {
    e.attributes()
        .flatten()
        .find(|a| a.key.as_ref() == b"m:val")
        .map_or(true, |a| {
            let v = String::from_utf8_lossy(&a.value);
            !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off")
        })
}

fn mark_parent_run_attr(stack: &mut [(String, Vec<(String, String)>, Vec<Node>)], key: &str) {
    if let Some(parent) = stack.last_mut() {
        if parent.0 == "m:r" && !parent.1.iter().any(|(k, _)| k == key) {
            parent.1.push((key.to_string(), "1".to_string()));
        }
    }
}

fn parse_nodes(xml: &str) -> Result<Vec<Node>, OmmlError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<(String, Vec<(String, String)>, Vec<Node>)> = Vec::new();
    let mut roots = Vec::new();
    let mut skip_depth = 0usize;
    let mut mrpr_depth = 0usize;

    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(Event::Start(e)) => {
                if skip_depth > 0 {
                    skip_depth += 1;
                    if stack.len() + skip_depth + mrpr_depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    continue;
                }
                if mrpr_depth > 0 {
                    mrpr_depth += 1;
                    if stack.len() + skip_depth + mrpr_depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    if mrpr_depth == 2 && is_nor_attr_enabled(&e) {
                        match e.name().as_ref() {
                            b"m:nor" => mark_parent_run_attr(&mut stack, "m:nor"),
                            b"m:aln" => mark_parent_run_attr(&mut stack, "m:aln"),
                            _ => {}
                        }
                    }
                    continue;
                }
                let qname = e.name();
                if matches!(qname.as_ref(), b"w:rPr" | b"m:ctrlPr") {
                    skip_depth = 1;
                    if stack.len() + skip_depth + mrpr_depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    continue;
                }
                if qname.as_ref() == b"m:rPr" {
                    mrpr_depth = 1;
                    if stack.len() + skip_depth + mrpr_depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    continue;
                }
                if stack.len() >= MAX_OMML_DEPTH {
                    return Err(OmmlError::NestingLimitExceeded);
                }
                let name = String::from_utf8_lossy(qname.as_ref()).into_owned();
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
                if skip_depth > 0 {
                    continue;
                }
                if mrpr_depth > 0 {
                    if mrpr_depth == 1 && is_nor_attr_enabled(&e) {
                        match e.name().as_ref() {
                            b"m:nor" => mark_parent_run_attr(&mut stack, "m:nor"),
                            b"m:aln" => mark_parent_run_attr(&mut stack, "m:aln"),
                            _ => {}
                        }
                    }
                    continue;
                }
                if matches!(e.name().as_ref(), b"w:rPr" | b"m:rPr" | b"m:ctrlPr") {
                    continue;
                }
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
                if skip_depth > 0 || mrpr_depth > 0 {
                    continue;
                }
                let txt = e
                    .unescape()
                    .map_err(|err| OmmlError::XmlParse(err.to_string()))?
                    .into_owned();
                if let Some(parent) = stack.last_mut() {
                    parent.2.push(Node::Text(txt));
                }
            }
            Ok(Event::End(_)) => {
                if skip_depth > 0 {
                    skip_depth -= 1;
                    continue;
                }
                if mrpr_depth > 0 {
                    mrpr_depth -= 1;
                    continue;
                }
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
            Err(e) => return Err(OmmlError::XmlParse(e.to_string())),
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

fn render_children_into(node: &Node, out: &mut String) {
    if let Node::Elem { children, .. } = node {
        for child in children {
            render_into(child, out);
        }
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

fn push_wrapped(s: &str, out: &mut String) {
    if s.chars().count() == 1 && !s.contains('\\') && !s.contains('^') && !s.contains('_') {
        out.push_str(s);
    } else {
        out.push('{');
        out.push_str(s);
        out.push('}');
    }
}

fn render_matrix_rows_into(matrix_node: &Node, out: &mut String) {
    let Node::Elem { children, .. } = matrix_node else {
        return;
    };
    let mut first_row = true;
    for mr in children
        .iter()
        .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:mr"))
    {
        if !first_row {
            out.push_str(r" \\ ");
        }
        first_row = false;
        if let Node::Elem { children: cells, .. } = mr {
            let mut first_cell = true;
            for cell in cells
                .iter()
                .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
            {
                if !first_cell {
                    out.push_str(" & ");
                }
                first_cell = false;
                render_into(cell, out);
            }
        }
    }
}

fn push_limit_base(base: &str, out: &mut String) {
    let mapped = match base.trim() {
        "lim" => r"\lim",
        "max" => r"\max",
        "min" => r"\min",
        "sup" => r"\sup",
        "inf" => r"\inf",
        "lim sup" => r"\limsup",
        "lim inf" => r"\liminf",
        "arg max" => r"\argmax",
        "arg min" => r"\argmin",
        other => other,
    };
    out.push_str(mapped);
}

fn is_nobar_frac(node: &Node) -> bool {
    matches!(node, Node::Elem { name, .. } if name == "m:f")
        && find_child(node, "m:fPr")
            .and_then(|p| find_child(p, "m:type"))
            .and_then(|t| attr_val(t, "m:val"))
            == Some("noBar")
}

fn run_ends_with_hash(node: &Node) -> bool {
    let Node::Elem { name, children, .. } = node else {
        return false;
    };
    if name != "m:r" {
        return false;
    }
    let mut last_non_ws: Option<char> = None;
    for c in children {
        if let Node::Elem {
            name: cn,
            children: tchildren,
            ..
        } = c
        {
            if cn == "m:t" {
                for tc in tchildren {
                    if let Node::Text(txt) = tc {
                        if let Some(ch) = txt.trim_end().chars().next_back() {
                            last_non_ws = Some(ch);
                        }
                    }
                }
            }
        }
    }
    last_non_ws == Some('#')
}

fn eq_arr_has_numbering_marker(e_lines: &[&Node]) -> bool {
    e_lines.iter().any(|line| {
        let Node::Elem { children, .. } = line else {
            return false;
        };
        let non_empty: Vec<&Node> = children
            .iter()
            .filter(|n| !matches!(n, Node::Text(t) if t.is_empty()))
            .collect();
        non_empty.windows(2).any(|w| {
            run_ends_with_hash(w[0])
                && matches!(w[1], Node::Elem { name, .. } if name == "m:d")
        })
    })
}

fn render_node(node: &Node) -> String {
    let mut out = String::new();
    render_into(node, &mut out);
    out
}

fn render_into(node: &Node, out: &mut String) {
    match node {
        Node::Text(t) => out.push_str(t),
        Node::Elem { name, children, .. } => match name.as_str() {
            "m:oMathPara" | "m:oMath" | "m:e" | "m:num" | "m:den" | "m:sub" | "m:sup"
            | "m:deg" | "m:lim" => {
                for c in children {
                    render_into(c, out);
                }
            }
            "m:r" => {
                if attr_val(node, "m:aln") == Some("1") {
                    out.push('&');
                }
                let is_nor = attr_val(node, "m:nor") == Some("1");
                if is_nor {
                    out.push_str(r"\text{");
                }
                for c in children {
                    if let Node::Elem { name: cn, .. } = c {
                        if cn == "m:t" {
                            render_children_into(c, out);
                        }
                    }
                }
                if is_nor {
                    out.push('}');
                }
            }
            "m:aln" => out.push('&'),
            "m:t" => render_children_into(node, out),
            "m:f" => {
                out.push_str(r"\frac{");
                if let Some(num) = find_child(node, "m:num") {
                    render_into(num, out);
                }
                out.push_str("}{");
                if let Some(den) = find_child(node, "m:den") {
                    render_into(den, out);
                }
                out.push('}');
            }
            "m:sSup" => {
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                let sup = find_child(node, "m:sup").map(render_node).unwrap_or_default();
                if sup == "'" {
                    out.push('\'');
                } else {
                    out.push('^');
                    push_wrapped(&sup, out);
                }
            }
            "m:sSub" => {
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                let sub = find_child(node, "m:sub").map(render_node).unwrap_or_default();
                out.push('_');
                push_wrapped(&sub, out);
            }
            "m:sSubSup" => {
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                let sub = find_child(node, "m:sub").map(render_node).unwrap_or_default();
                let sup = find_child(node, "m:sup").map(render_node).unwrap_or_default();
                out.push('_');
                push_wrapped(&sub, out);
                out.push('^');
                push_wrapped(&sup, out);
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
                        if non_empty.len() == 1 {
                            if matches!(non_empty[0], Node::Elem { name, .. } if name == "m:m") {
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
                                    out.push_str(r"\begin{");
                                    out.push_str(env_name);
                                    out.push_str("} ");
                                    render_matrix_rows_into(non_empty[0], out);
                                    out.push_str(r" \end{");
                                    out.push_str(env_name);
                                    out.push('}');
                                    return;
                                }
                            } else if beg == "(" && end == ")" && is_nobar_frac(non_empty[0]) {
                                out.push_str(r"\binom{");
                                if let Some(num) = find_child(non_empty[0], "m:num") {
                                    render_into(num, out);
                                }
                                out.push_str("}{");
                                if let Some(den) = find_child(non_empty[0], "m:den") {
                                    render_into(den, out);
                                }
                                out.push('}');
                                return;
                            }
                        }
                    }
                }

                let beg_disp = if beg.is_empty() { "." } else { beg };
                let end_disp = if end.is_empty() { "." } else { end };
                out.push_str(r"\left");
                out.push_str(beg_disp);
                for (i, ec) in e_children.into_iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    render_into(ec, out);
                }
                out.push_str(r"\right");
                out.push_str(end_disp);
            }
            "m:m" => {
                out.push_str(r"\begin{matrix} ");
                render_matrix_rows_into(node, out);
                out.push_str(r" \end{matrix}");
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
                out.push_str(cmd);
                if !sub.is_empty() {
                    out.push('_');
                    push_wrapped(&sub, out);
                }
                if !sup.is_empty() {
                    out.push('^');
                    push_wrapped(&sup, out);
                }
                if let Some(body_node) = find_child(node, "m:e") {
                    out.push(' ');
                    let body_start = out.len();
                    render_into(body_node, out);
                    if out.len() == body_start {
                        out.pop();
                    }
                }
            }
            "m:limLow" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let lim = find_child(node, "m:lim")
                    .map(render_node)
                    .unwrap_or_default();
                push_limit_base(&base, out);
                out.push('_');
                push_wrapped(&lim, out);
            }
            "m:limUpp" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let lim = find_child(node, "m:lim")
                    .map(render_node)
                    .unwrap_or_default();
                push_limit_base(&base, out);
                out.push('^');
                push_wrapped(&lim, out);
            }
            "m:bar" => {
                let pos = find_child(node, "m:barPr")
                    .and_then(|p| find_child(p, "m:pos"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("top");
                out.push_str(if pos == "bot" { r"\underline{" } else { r"\bar{" });
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                out.push('}');
            }
            "m:acc" => {
                let chr = find_child(node, "m:accPr")
                    .and_then(|p| find_child(p, "m:chr"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("\u{0302}");
                let cmd = match chr {
                    "\u{20D7}" => r"\vec",
                    "\u{0303}" | "~" => r"\tilde",
                    "\u{0307}" => r"\dot",
                    "\u{0308}" => r"\ddot",
                    _ => r"\hat",
                };
                out.push_str(cmd);
                out.push('{');
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                out.push('}');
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
                out.push_str(r"\sqrt");
                if !deg.trim().is_empty() {
                    out.push('[');
                    out.push_str(&deg);
                    out.push(']');
                }
                out.push('{');
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                out.push('}');
            }
            "m:groupChr" => {
                let gpr = find_child(node, "m:groupChrPr");
                let chr = gpr
                    .and_then(|p| find_child(p, "m:chr"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("⏟");
                let pos = gpr
                    .and_then(|p| find_child(p, "m:pos"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("bot");
                let cmd = if chr == "⏞" || (chr != "⏟" && pos == "top") {
                    r"\overbrace{"
                } else {
                    r"\underbrace{"
                };
                out.push_str(cmd);
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                out.push('}');
            }
            "m:eqArr" => {
                let e_lines: Vec<&Node> = children
                    .iter()
                    .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
                    .collect();
                if e_lines.len() >= 2 && !eq_arr_has_numbering_marker(&e_lines) {
                    out.push_str(r"\begin{aligned} ");
                    for (i, c) in e_lines.iter().enumerate() {
                        if i > 0 {
                            out.push_str(r" \\ ");
                        }
                        render_into(c, out);
                    }
                    out.push_str(r" \end{aligned}");
                } else {
                    for (i, c) in e_lines.iter().enumerate() {
                        if i > 0 {
                            out.push_str(" ; ");
                        }
                        render_into(c, out);
                    }
                }
            }
            "m:rPr" | "m:sSupPr" | "m:sSubPr" | "m:sSubSupPr" | "m:fPr" | "m:dPr"
            | "m:eqArrPr" | "m:ctrlPr" | "w:rPr" | "m:oMathParaPr" | "m:naryPr"
            | "m:limLowPr" | "m:limUppPr" | "m:mPr" | "m:accPr" | "m:barPr"
            | "m:radPr" | "m:groupChrPr" => {}
            _ => {
                for c in children {
                    render_into(c, out);
                }
            }
        },
    }
}

/// Converts an `<m:oMath>` or `<m:oMathPara>` XML fragment into a concise
/// LaTeX-style string, returning `OmmlError::NestingLimitExceeded` when
/// element nesting exceeds `MAX_OMML_DEPTH`.
pub fn try_extract_readable_math(omml_xml: &str) -> Result<String, OmmlError> {
    let roots = parse_nodes(omml_xml)?;
    let mut out = String::new();
    for root in &roots {
        render_into(root, &mut out);
    }
    let trimmed = out.trim();
    if trimmed.len() == out.len() {
        Ok(out)
    } else {
        Ok(trimmed.to_string())
    }
}

/// Converts an `<m:oMath>` or `<m:oMathPara>` XML fragment into a concise
/// LaTeX-style string suitable for AI agent reading.
pub fn extract_readable_math(omml_xml: &str) -> String {
    try_extract_readable_math(omml_xml).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile_latex_to_omml;

    #[test]
    fn extracts_nary_matrices_cases_limits_accents_and_nth_roots() {
        let sum = compile_latex_to_omml(r"\sum_{i=1}^{N} x_i", false).unwrap();
        assert_eq!(extract_readable_math(&sum), r"\sum_{i=1}^N x_i");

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

    #[test]
    fn parse_nodes_skips_property_subtrees_and_preserves_extraction_parity() {
        let xml = concat!(
            r#"<m:oMath xmlns:m="http://schemas.openxmlformats.org/officeDocument/2006/math" xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
            r#"<m:f><m:fPr><m:ctrlPr><w:rPr><w:rFonts w:ascii="Cambria Math"/><w:t>SHOULD_BE_SKIPPED</w:t></w:rPr></m:ctrlPr></m:fPr>"#,
            r#"<m:num><m:r><m:rPr><m:sty m:val="p"/></m:rPr><w:rPr><w:i/></w:rPr><m:t>a</m:t></m:r></m:num>"#,
            r#"<m:den><m:r><m:rPr/><w:rPr/><m:t>b</m:t></m:r></m:den>"#,
            r#"</m:f></m:oMath>"#,
        );
        let roots = parse_nodes(xml).unwrap();
        let has_skipped_tag = |nodes: &[Node]| {
            fn walk(n: &Node) -> bool {
                match n {
                    Node::Text(_) => false,
                    Node::Elem { name, children, .. } => {
                        matches!(name.as_str(), "w:rPr" | "m:rPr" | "m:ctrlPr")
                            || children.iter().any(walk)
                    }
                }
            }
            nodes.iter().any(walk)
        };
        assert!(!has_skipped_tag(&roots));
        assert_eq!(extract_readable_math(xml), r"\frac{a}{b}");
    }

    #[test]
    fn extracts_aligned_overbrace_underbrace_binom_and_normal_text() {
        let aligned = compile_latex_to_omml(
            r"\begin{aligned} a &= b + 1 \\ c &= d \end{aligned}",
            true,
        )
        .unwrap();
        assert_eq!(
            extract_readable_math(&aligned),
            r"\begin{aligned} a&=b+1 \\ c&=d \end{aligned}"
        );

        let numbered = compile_latex_to_omml(r"E = mc^2 #(1)", true).unwrap();
        let num_s = extract_readable_math(&numbered);
        assert!(!num_s.contains(r"\begin{aligned}"), "got: {num_s}");
        assert!(num_s.contains(r"#\left(1\right)"), "got: {num_s}");

        let multi_numbered = r#"<m:oMathPara><m:oMath><m:eqArr><m:e><m:r><m:t>a=1</m:t></m:r><m:r><m:t>#</m:t></m:r><m:d><m:e><m:r><m:t>1</m:t></m:r></m:e></m:d></m:e><m:e><m:r><m:t>b=2</m:t></m:r></m:e></m:eqArr></m:oMath></m:oMathPara>"#;
        let multi_num_s = extract_readable_math(multi_numbered);
        assert!(!multi_num_s.contains(r"\begin{aligned}"), "got: {multi_num_s}");
        assert!(multi_num_s.contains(" ; "), "got: {multi_num_s}");

        let ob = compile_latex_to_omml(r"\overbrace{a+b}^{n}", false).unwrap();
        assert_eq!(extract_readable_math(&ob), r"\overbrace{a+b}^n");

        let ub = compile_latex_to_omml(r"\underbrace{x+y}_{m+1}", false).unwrap();
        assert_eq!(extract_readable_math(&ub), r"\underbrace{x+y}_{m+1}");

        let binom = compile_latex_to_omml(r"\binom{n}{k}", false).unwrap();
        assert_eq!(extract_readable_math(&binom), r"\binom{n}{k}");

        let txt = compile_latex_to_omml(r"\text{for all } x + \mathrm{KE}", false).unwrap();
        assert_eq!(extract_readable_math(&txt), r"\text{for all }x+KE");
    }

    #[test]
    fn enforces_max_omml_depth_in_extractor() {
        let mut xml = String::from("<m:oMath>");
        for _ in 0..=MAX_OMML_DEPTH {
            xml.push_str("<m:f><m:num>");
        }
        xml.push_str("<m:r><m:t>x</m:t></m:r>");
        for _ in 0..=MAX_OMML_DEPTH {
            xml.push_str("</m:num><m:den><m:r><m:t>1</m:t></m:r></m:den></m:f>");
        }
        xml.push_str("</m:oMath>");

        assert!(matches!(
            try_extract_readable_math(&xml),
            Err(OmmlError::NestingLimitExceeded)
        ));
        assert_eq!(extract_readable_math(&xml), "");
    }
}
