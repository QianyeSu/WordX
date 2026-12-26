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

fn is_st_on_off_true(val: &str) -> bool {
    !matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "off"
    )
}

fn is_nor_attr_enabled(e: &quick_xml::events::BytesStart<'_>) -> Result<bool, OmmlError> {
    for attr in e.attributes() {
        let a = attr.map_err(|err| OmmlError::XmlParse(err.to_string()))?;
        if a.key.as_ref() == "m:val" {
            let v = wordx_span::decode_attr_value(&a)
                .map_err(|err| OmmlError::XmlParse(err.to_string()))?;
            return Ok(is_st_on_off_true(&v));
        }
    }
    Ok(true)
}

fn is_omml_flag_on(parent: Option<&Node>, child_name: &str) -> bool {
    let Some(flag) = parent.and_then(|p| find_child(p, child_name)) else {
        return false;
    };
    match attr_val(flag, "m:val").or_else(|| attr_val(flag, "w:val")) {
        Some(v) => is_st_on_off_true(v),
        None => true,
    }
}

fn decode_attrs(e: &quick_xml::events::BytesStart<'_>) -> Result<Vec<(String, String)>, OmmlError> {
    let mut attrs = Vec::new();
    for attr in e.attributes() {
        let a = attr.map_err(|err| OmmlError::XmlParse(err.to_string()))?;
        let val = wordx_span::decode_attr_value(&a)
            .map_err(|err| OmmlError::XmlParse(err.to_string()))?
            .into_owned();
        attrs.push((a.key.as_ref().to_string(), val));
    }
    Ok(attrs)
}

type StackFrame = (String, Vec<(String, String)>, Vec<Node>);

fn mark_parent_run_attr_val(stack: &mut [StackFrame], key: &str, val: String) {
    if let Some(parent) = stack.last_mut()
        && parent.0 == "m:r"
        && !parent.1.iter().any(|(k, _)| k == key)
    {
        parent.1.push((key.to_string(), val));
    }
}

fn mark_parent_run_attr(stack: &mut [StackFrame], key: &str) {
    mark_parent_run_attr_val(stack, key, "1".to_string());
}

fn inspect_rpr_child(
    e: &quick_xml::events::BytesStart<'_>,
    stack: &mut [StackFrame],
) -> Result<(), OmmlError> {
    match e.name().as_ref() {
        "m:nor" => {
            if is_nor_attr_enabled(e)? {
                mark_parent_run_attr(stack, "m:nor");
            }
        }
        "m:aln" => {
            if is_nor_attr_enabled(e)? {
                mark_parent_run_attr(stack, "m:aln");
            }
        }
        "m:scr" | "m:sty" => {
            let key = e.name().as_ref().to_string();
            for attr in e.attributes() {
                let a = attr.map_err(|err| OmmlError::XmlParse(err.to_string()))?;
                if a.key.as_ref() == "m:val" {
                    let val = wordx_span::decode_attr_value(&a)
                        .map_err(|err| OmmlError::XmlParse(err.to_string()))?
                        .into_owned();
                    mark_parent_run_attr_val(stack, &key, val);
                    break;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_nodes(xml: &str) -> Result<Vec<Node>, OmmlError> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);
    let mut stack: Vec<StackFrame> = Vec::new();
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
                    if mrpr_depth == 2 {
                        inspect_rpr_child(&e, &mut stack)?;
                    }
                    continue;
                }
                let qname = e.name();
                if matches!(qname.as_ref(), "w:rPr" | "m:ctrlPr") {
                    skip_depth = 1;
                    if stack.len() + skip_depth + mrpr_depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    continue;
                }
                if qname.as_ref() == "m:rPr" {
                    mrpr_depth = 1;
                    if stack.len() + skip_depth + mrpr_depth > MAX_OMML_DEPTH {
                        return Err(OmmlError::NestingLimitExceeded);
                    }
                    continue;
                }
                if stack.len() >= MAX_OMML_DEPTH {
                    return Err(OmmlError::NestingLimitExceeded);
                }
                let name = qname.as_ref().to_string();
                let attrs = decode_attrs(&e)?;
                stack.push((name, attrs, Vec::new()));
            }
            Ok(Event::Empty(e)) => {
                if skip_depth > 0 {
                    continue;
                }
                if mrpr_depth > 0 {
                    if mrpr_depth == 1 {
                        inspect_rpr_child(&e, &mut stack)?;
                    }
                    continue;
                }
                if matches!(e.name().as_ref(), "w:rPr" | "m:rPr" | "m:ctrlPr") {
                    continue;
                }
                let name = e.name().as_ref().to_string();
                let attrs = decode_attrs(&e)?;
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
                let txt = e.xml10_content().into_owned();
                if let Some(parent) = stack.last_mut() {
                    parent.2.push(Node::Text(txt));
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if skip_depth > 0 || mrpr_depth > 0 {
                    continue;
                }
                let txt = wordx_span::decode_general_ref(&e)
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

fn push_script(marker: char, raw: &str, out: &mut String) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        out.push(marker);
        push_wrapped(trimmed, out);
    }
}

fn is_ascii_primes(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c == '\'')
}

fn push_sup_script(raw: &str, out: &mut String) {
    let trimmed = raw.trim();
    if is_ascii_primes(trimmed) {
        out.push_str(trimmed);
    } else {
        push_script('^', raw, out);
    }
}

fn is_single_atom_rendered(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(first) = chars.next() else {
        return true;
    };
    if chars.next().is_none() {
        return !matches!(first, '^' | '_' | '\\' | '{' | '}');
    }
    if first != '\\' {
        return false;
    }
    let rest = &s[1..];
    let cmd_len = rest
        .char_indices()
        .find(|(_, c)| !c.is_ascii_alphabetic())
        .map_or(rest.len(), |(idx, _)| idx);
    if cmd_len == 0 {
        return false;
    }
    let after_cmd = &rest[cmd_len..];
    if after_cmd.is_empty() {
        return true;
    }
    if !after_cmd.starts_with('{') {
        return false;
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (idx, ch) in after_cmd.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return idx + ch.len_utf8() == after_cmd.len();
                }
            }
            _ => {}
        }
    }
    false
}

fn script_base_needs_braces(base_node: &Node, rendered: &str) -> bool {
    let trimmed = rendered.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Node::Elem { children, .. } = base_node else {
        return !is_single_atom_rendered(trimmed);
    };
    let non_empty: Vec<&Node> = children
        .iter()
        .filter(|c| !matches!(c, Node::Text(t) if t.is_empty()))
        .collect();
    if non_empty.len() != 1 {
        return true;
    }
    match non_empty[0] {
        Node::Elem { name, .. } => match name.as_str() {
            "m:d" | "m:acc" | "m:bar" | "m:rad" | "m:borderBox" | "m:groupChr" | "m:m" => false,
            "m:f" => frac_type(non_empty[0]) == Some("lin"),
            "m:sSup" | "m:sSub" | "m:sSubSup" | "m:sPre" | "m:limLow" | "m:limUpp" | "m:nary"
            | "m:func" => true,
            _ => !is_single_atom_rendered(trimmed),
        },
        Node::Text(_) => !is_single_atom_rendered(trimmed),
    }
}

fn render_script_base_into(base_node: &Node, out: &mut String) {
    let rendered = render_node(base_node);
    if script_base_needs_braces(base_node, &rendered) {
        out.push('{');
        out.push_str(&rendered);
        out.push('}');
    } else {
        out.push_str(&rendered);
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
        if let Node::Elem {
            children: cells, ..
        } = mr
        {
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

fn strip_mathrm(s: &str) -> &str {
    let t = s.trim();
    if let Some(inner) = t
        .strip_prefix(r"\mathrm{")
        .and_then(|x| x.strip_suffix('}'))
        && !inner.contains('{')
        && !inner.contains('}')
    {
        return inner.trim();
    }
    t
}

fn normalize_extracted_sty(raw: Option<&str>) -> Option<&'static str> {
    match raw.map(str::trim) {
        Some(s) if s.eq_ignore_ascii_case("b") || s.eq_ignore_ascii_case("bold") => Some("b"),
        Some(s)
            if s.eq_ignore_ascii_case("bi")
                || s.eq_ignore_ascii_case("bold-italic")
                || s.eq_ignore_ascii_case("bolditalic") =>
        {
            Some("bi")
        }
        Some(s) if s.eq_ignore_ascii_case("p") || s.eq_ignore_ascii_case("plain") => Some("p"),
        _ => None,
    }
}

fn is_lowercase_greek(c: char) -> bool {
    ('\u{03B1}'..='\u{03C9}').contains(&c)
        || matches!(
            c,
            '\u{03D1}' | '\u{03D5}' | '\u{03D6}' | '\u{03F0}' | '\u{03F1}' | '\u{03F5}'
        )
}

fn is_mathrm_letter(c: char) -> bool {
    c.is_ascii_alphabetic() || is_lowercase_greek(c)
}

fn should_wrap_mathrm(text: &str) -> bool {
    text.chars().any(is_mathrm_letter)
}

fn render_plain_run_into(run_text: &str, out: &mut String) {
    if run_text == " mod " {
        if !out.is_empty() && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
        out.push_str(r"\bmod ");
        return;
    }

    if !should_wrap_mathrm(run_text) {
        out.push_str(run_text);
        return;
    }

    let mut i = 0usize;
    let n = run_text.len();
    while i < n {
        let Some(ch) = run_text[i..].chars().next() else {
            break;
        };
        if !is_mathrm_letter(ch) {
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        let start = i;
        let mut end = i + ch.len_utf8();
        let mut prev_ch = ch;
        while end < n {
            let rest = &run_text[end..];
            let Some(nc) = rest.chars().next() else {
                break;
            };
            if is_mathrm_letter(nc) || nc.is_ascii_digit() {
                end += nc.len_utf8();
                prev_ch = nc;
            } else if nc == '.'
                && prev_ch.is_ascii_digit()
                && rest[1..].chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                end += 1;
                prev_ch = '.';
            } else if nc == '/' && rest[1..].chars().next().is_some_and(is_mathrm_letter) {
                end += 1;
                prev_ch = '/';
            } else if nc == '+' && rest[1..].chars().next().is_none_or(is_mathrm_letter) {
                end += 1;
                prev_ch = '+';
            } else if nc.is_whitespace() {
                let ws_len = rest
                    .char_indices()
                    .find(|(_, c)| !c.is_whitespace())
                    .map_or(rest.len(), |(idx, _)| idx);
                let after_ws = &rest[ws_len..];
                let is_bmod_next = after_ws.strip_prefix("mod").is_some_and(|after_mod| {
                    after_mod.chars().next().is_some_and(char::is_whitespace)
                });
                if ws_len < rest.len()
                    && after_ws.chars().next().is_some_and(is_mathrm_letter)
                    && &run_text[start..end] != "mod"
                    && !is_bmod_next
                {
                    end += ws_len;
                    prev_ch = rest[..ws_len].chars().next_back().unwrap_or(' ');
                } else {
                    break;
                }
            } else {
                break;
            }
        }

        let word = &run_text[start..end];
        if word == "mod"
            && start > 0
            && run_text[..start].ends_with(char::is_whitespace)
            && end < n
            && run_text[end..].starts_with(char::is_whitespace)
        {
            out.push_str(r"\bmod");
        } else {
            out.push_str(r"\mathrm{");
            out.push_str(word);
            out.push('}');
        }
        i = end;
    }
}

fn normalize_func_name(raw: &str) -> String {
    let t = strip_mathrm(raw);
    match t {
        "sin" | "cos" | "tan" | "cot" | "sec" | "csc" | "arcsin" | "arccos" | "arctan" | "sinh"
        | "cosh" | "tanh" | "log" | "ln" | "exp" | "det" | "dim" | "ker" | "tr" | "lim" | "max"
        | "min" | "sup" | "inf" => format!(r"\{t}"),
        "lim sup" => r"\limsup".to_string(),
        "lim inf" => r"\liminf".to_string(),
        "arg max" => r"\argmax".to_string(),
        "arg min" => r"\argmin".to_string(),
        _ => raw.trim().to_string(),
    }
}

fn push_limit_base(base: &str, out: &mut String) {
    let mapped = match strip_mathrm(base) {
        "lim" => r"\lim",
        "max" => r"\max",
        "min" => r"\min",
        "sup" => r"\sup",
        "inf" => r"\inf",
        "lim sup" => r"\limsup",
        "lim inf" => r"\liminf",
        "arg max" => r"\argmax",
        "arg min" => r"\argmin",
        _ => base,
    };
    out.push_str(mapped);
}

fn frac_type(node: &Node) -> Option<&str> {
    if !matches!(node, Node::Elem { name, .. } if name == "m:f") {
        return None;
    }
    find_child(node, "m:fPr")
        .and_then(|p| find_child(p, "m:type"))
        .and_then(|t| attr_val(t, "m:val"))
        .map(str::trim)
}

fn is_nobar_frac(node: &Node) -> bool {
    frac_type(node) == Some("noBar")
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
            && cn == "m:t"
        {
            for tc in tchildren {
                if let Node::Text(txt) = tc
                    && let Some(ch) = txt.trim_end().chars().next_back()
                {
                    last_non_ws = Some(ch);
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
            run_ends_with_hash(w[0]) && matches!(w[1], Node::Elem { name, .. } if name == "m:d")
        })
    })
}

#[inline(never)]
fn render_delim(node: &Node, children: &[Node], out: &mut String) {
    let dpr = find_child(node, "m:dPr");
    let beg = dpr
        .and_then(|p| find_child(p, "m:begChr"))
        .and_then(|c| attr_val(c, "m:val"))
        .unwrap_or("(");
    let sep = dpr
        .and_then(|p| find_child(p, "m:sepChr"))
        .and_then(|c| attr_val(c, "m:val"))
        .unwrap_or(",");
    let end = dpr
        .and_then(|p| find_child(p, "m:endChr"))
        .and_then(|c| attr_val(c, "m:val"))
        .unwrap_or(")");

    let e_children: Vec<&Node> = children
        .iter()
        .filter(|c| matches!(c, Node::Elem { name, .. } if name == "m:e"))
        .collect();
    if e_children.len() == 1
        && let Node::Elem {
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

    let beg_disp = if beg.is_empty() { "." } else { beg };
    let end_disp = if end.is_empty() { "." } else { end };
    out.push_str(r"\left");
    out.push_str(beg_disp);
    for (i, ec) in e_children.into_iter().enumerate() {
        if i > 0 {
            out.push_str(sep);
        }
        render_into(ec, out);
    }
    out.push_str(r"\right");
    out.push_str(end_disp);
}

#[inline(never)]
fn render_nary(node: &Node, out: &mut String) {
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
    let sub_hidden = is_omml_flag_on(npr, "m:subHide");
    let sup_hidden = is_omml_flag_on(npr, "m:supHide");
    let sub = if sub_hidden {
        String::new()
    } else {
        find_child(node, "m:sub")
            .map(render_node)
            .unwrap_or_default()
    };
    let sup = if sup_hidden {
        String::new()
    } else {
        find_child(node, "m:sup")
            .map(render_node)
            .unwrap_or_default()
    };
    out.push_str(cmd);
    push_script('_', &sub, out);
    push_script('^', &sup, out);
    if let Some(body_node) = find_child(node, "m:e") {
        out.push(' ');
        let body_start = out.len();
        render_into(body_node, out);
        if out.len() == body_start {
            out.pop();
        }
    }
}

#[inline(never)]
fn render_rad(node: &Node, out: &mut String) {
    let deg_hide = is_omml_flag_on(find_child(node, "m:radPr"), "m:degHide");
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

#[inline(never)]
fn render_eq_arr(children: &[Node], out: &mut String) {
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

fn render_node(node: &Node) -> String {
    let mut out = String::new();
    render_into(node, &mut out);
    out
}

fn render_into(node: &Node, out: &mut String) {
    match node {
        Node::Text(t) => out.push_str(t),
        Node::Elem { name, children, .. } => match name.as_str() {
            "m:oMathPara" | "m:oMath" | "m:e" | "m:num" | "m:den" | "m:sub" | "m:sup" | "m:deg"
            | "m:lim" | "m:fName" => {
                for c in children {
                    render_into(c, out);
                }
            }
            "m:r" => {
                if attr_val(node, "m:aln") == Some("1") {
                    out.push('&');
                }
                let is_nor = attr_val(node, "m:nor") == Some("1");
                let scr_cmd = if is_nor {
                    None
                } else {
                    match attr_val(node, "m:scr") {
                        Some("sans-serif") => Some(r"\mathsf{"),
                        Some("fraktur") => Some(r"\mathfrak{"),
                        Some("monospace") => Some(r"\mathtt{"),
                        Some("double-struck") => Some(r"\mathbb{"),
                        Some("script") => Some(r"\mathcal{"),
                        _ => None,
                    }
                };
                let mut run_text = String::new();
                for c in children {
                    if let Node::Elem { name: cn, .. } = c
                        && cn == "m:t"
                    {
                        render_children_into(c, &mut run_text);
                    }
                }
                if is_nor {
                    out.push_str(r"\text{");
                    out.push_str(&run_text);
                    out.push('}');
                } else if let Some(cmd) = scr_cmd {
                    let is_bold = normalize_extracted_sty(attr_val(node, "m:sty")) == Some("b")
                        && !run_text.trim().is_empty();
                    if is_bold {
                        out.push_str(r"\mathbf{");
                    }
                    out.push_str(cmd);
                    out.push_str(&run_text);
                    out.push('}');
                    if is_bold {
                        out.push('}');
                    }
                } else if run_text.trim().is_empty() {
                    out.push_str(&run_text);
                } else {
                    match normalize_extracted_sty(attr_val(node, "m:sty")) {
                        Some("b") => {
                            out.push_str(r"\mathbf{");
                            out.push_str(&run_text);
                            out.push('}');
                        }
                        Some("bi") => {
                            out.push_str(r"\boldsymbol{");
                            out.push_str(&run_text);
                            out.push('}');
                        }
                        Some("p") => render_plain_run_into(&run_text, out),
                        _ => out.push_str(&run_text),
                    }
                }
            }
            "m:aln" => out.push('&'),
            "m:t" => render_children_into(node, out),
            "m:f" => match frac_type(node) {
                Some("noBar") => {
                    out.push_str(r"\substack{");
                    if let Some(num) = find_child(node, "m:num") {
                        render_into(num, out);
                    }
                    out.push_str(r" \\ ");
                    if let Some(den) = find_child(node, "m:den") {
                        render_into(den, out);
                    }
                    out.push('}');
                }
                Some("lin") => {
                    if let Some(num) = find_child(node, "m:num") {
                        render_into(num, out);
                    }
                    out.push('/');
                    if let Some(den) = find_child(node, "m:den") {
                        render_into(den, out);
                    }
                }
                _ => {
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
            },
            "m:sSup" => {
                if let Some(base) = find_child(node, "m:e") {
                    render_script_base_into(base, out);
                }
                let sup = find_child(node, "m:sup")
                    .map(render_node)
                    .unwrap_or_default();
                push_sup_script(&sup, out);
            }
            "m:sSub" => {
                if let Some(base) = find_child(node, "m:e") {
                    render_script_base_into(base, out);
                }
                let sub = find_child(node, "m:sub")
                    .map(render_node)
                    .unwrap_or_default();
                push_script('_', &sub, out);
            }
            "m:sSubSup" => {
                if let Some(base) = find_child(node, "m:e") {
                    render_script_base_into(base, out);
                }
                let sub = find_child(node, "m:sub")
                    .map(render_node)
                    .unwrap_or_default();
                let sup = find_child(node, "m:sup")
                    .map(render_node)
                    .unwrap_or_default();
                push_script('_', &sub, out);
                push_sup_script(&sup, out);
            }
            "m:sPre" => {
                let sup = find_child(node, "m:sup")
                    .map(render_node)
                    .unwrap_or_default();
                let sub = find_child(node, "m:sub")
                    .map(render_node)
                    .unwrap_or_default();
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                out.push_str(r"\prescript{");
                out.push_str(&sup);
                out.push_str("}{");
                out.push_str(&sub);
                out.push_str("}{");
                out.push_str(&base);
                out.push('}');
            }
            "m:func" => {
                let fname_raw = find_child(node, "m:fName")
                    .map(render_node)
                    .unwrap_or_default();
                let arg = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let fname = normalize_func_name(&fname_raw);
                out.push_str(&fname);
                if !arg.is_empty() {
                    if fname.starts_with('\\')
                        && fname
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_ascii_alphabetic())
                        && arg
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_ascii_alphanumeric())
                    {
                        out.push(' ');
                    }
                    out.push_str(&arg);
                }
            }
            "m:borderBox" => {
                out.push_str(r"\boxed{");
                if let Some(base) = find_child(node, "m:e") {
                    render_into(base, out);
                }
                out.push('}');
            }
            "m:d" => render_delim(node, children, out),
            "m:m" => {
                out.push_str(r"\begin{matrix} ");
                render_matrix_rows_into(node, out);
                out.push_str(r" \end{matrix}");
            }
            "m:nary" => render_nary(node, out),
            "m:limLow" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let lim = find_child(node, "m:lim")
                    .map(render_node)
                    .unwrap_or_default();
                push_limit_base(&base, out);
                push_script('_', &lim, out);
            }
            "m:limUpp" => {
                let base = find_child(node, "m:e").map(render_node).unwrap_or_default();
                let lim = find_child(node, "m:lim")
                    .map(render_node)
                    .unwrap_or_default();
                push_limit_base(&base, out);
                push_script('^', &lim, out);
            }
            "m:bar" => {
                let pos = find_child(node, "m:barPr")
                    .and_then(|p| find_child(p, "m:pos"))
                    .and_then(|c| attr_val(c, "m:val"))
                    .unwrap_or("top");
                out.push_str(if pos == "bot" {
                    r"\underline{"
                } else {
                    r"\bar{"
                });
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
            "m:rad" => render_rad(node, out),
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
            "m:eqArr" => render_eq_arr(children, out),
            "m:rPr" | "m:sSupPr" | "m:sSubPr" | "m:sSubSupPr" | "m:sPrePr" | "m:fPr" | "m:dPr"
            | "m:eqArrPr" | "m:ctrlPr" | "w:rPr" | "m:oMathParaPr" | "m:naryPr" | "m:limLowPr"
            | "m:limUppPr" | "m:mPr" | "m:accPr" | "m:barPr" | "m:radPr" | "m:groupChrPr"
            | "m:funcPr" | "m:borderBoxPr" => {}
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

        let mat =
            compile_latex_to_omml(r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}", true).unwrap();
        assert_eq!(
            extract_readable_math(&mat),
            r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}"
        );

        let cases =
            compile_latex_to_omml(r"\begin{cases} x^2 & x>0 \\ 0 & x\le 0 \end{cases}", true)
                .unwrap();
        let cases_s = extract_readable_math(&cases);
        assert!(
            cases_s.starts_with(r"\begin{cases}") && cases_s.ends_with(r"\end{cases}"),
            "got: {cases_s}"
        );

        let lim = compile_latex_to_omml(r"\lim_{x\to 0} f(x)", false).unwrap();
        assert_eq!(extract_readable_math(&lim), r"\lim_{x→0}f(x)");

        let acc =
            compile_latex_to_omml(r"\vec{v} + \tilde{y} + \dot{x} + \ddot{x}", false).unwrap();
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
        assert_eq!(extract_readable_math(xml), r"\frac{\mathrm{a}}{b}");
    }

    #[test]
    fn extracts_aligned_overbrace_underbrace_binom_and_normal_text() {
        let aligned =
            compile_latex_to_omml(r"\begin{aligned} a &= b + 1 \\ c &= d \end{aligned}", true)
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
        assert!(
            !multi_num_s.contains(r"\begin{aligned}"),
            "got: {multi_num_s}"
        );
        assert!(multi_num_s.contains(" ; "), "got: {multi_num_s}");

        let ob = compile_latex_to_omml(r"\overbrace{a+b}^{n}", false).unwrap();
        assert_eq!(extract_readable_math(&ob), r"\overbrace{a+b}^n");

        let ub = compile_latex_to_omml(r"\underbrace{x+y}_{m+1}", false).unwrap();
        assert_eq!(extract_readable_math(&ub), r"\underbrace{x+y}_{m+1}");

        let binom = compile_latex_to_omml(r"\binom{n}{k}", false).unwrap();
        assert_eq!(extract_readable_math(&binom), r"\binom{n}{k}");

        let txt = compile_latex_to_omml(r"\text{for all } x + \mathrm{KE}", false).unwrap();
        assert_eq!(extract_readable_math(&txt), r"\text{for all }x+\mathrm{KE}");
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

    #[test]
    fn extracts_sep_chr_spre_func_border_box_scr_and_standalone_nobar_frac() {
        let braket = r#"<m:oMath><m:d><m:dPr><m:begChr m:val="⟨"/><m:sepChr m:val="|"/><m:endChr m:val="⟩"/></m:dPr><m:e><m:r><m:t>ψ</m:t></m:r></m:e><m:e><m:r><m:t>φ</m:t></m:r></m:e></m:d></m:oMath>"#;
        assert_eq!(extract_readable_math(braket), r"\left⟨ψ|φ\right⟩");

        let cond = r#"<m:oMath><m:r><m:t>P</m:t></m:r><m:d><m:dPr><m:begChr m:val="("/><m:sepChr m:val="|"/><m:endChr m:val=")"/></m:dPr><m:e><m:r><m:t>A</m:t></m:r></m:e><m:e><m:r><m:t>B</m:t></m:r></m:e></m:d></m:oMath>"#;
        assert_eq!(extract_readable_math(cond), r"P\left(A|B\right)");

        let spre = r#"<m:oMath><m:sPre><m:sPrePr><m:ctrlPr/></m:sPrePr><m:sub><m:r><m:t>92</m:t></m:r></m:sub><m:sup><m:r><m:t>238</m:t></m:r></m:sup><m:e><m:r><m:t>U</m:t></m:r></m:e></m:sPre></m:oMath>"#;
        assert_eq!(extract_readable_math(spre), r"\prescript{238}{92}{U}");

        let func = r#"<m:oMath><m:func><m:funcPr><m:ctrlPr/></m:funcPr><m:fName><m:r><m:t>sin</m:t></m:r></m:fName><m:e><m:r><m:t>x</m:t></m:r></m:e></m:func></m:oMath>"#;
        assert_eq!(extract_readable_math(func), r"\sin x");

        let custom_func = r#"<m:oMath><m:func><m:funcPr/><m:fName><m:r><m:t>f</m:t></m:r></m:fName><m:e><m:d><m:e><m:r><m:t>x</m:t></m:r></m:e></m:d></m:e></m:func></m:oMath>"#;
        assert_eq!(extract_readable_math(custom_func), r"f\left(x\right)");

        let bbox = r#"<m:oMath><m:borderBox><m:borderBoxPr><m:ctrlPr/></m:borderBoxPr><m:e><m:r><m:t>E=m</m:t></m:r><m:sSup><m:e><m:r><m:t>c</m:t></m:r></m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:e></m:borderBox></m:oMath>"#;
        assert_eq!(extract_readable_math(bbox), r"\boxed{E=mc^2}");

        let nobar = r#"<m:oMath><m:f><m:fPr><m:type m:val="noBar"/></m:fPr><m:num><m:r><m:t>i=1</m:t></m:r></m:num><m:den><m:r><m:t>i≠j</m:t></m:r></m:den></m:f></m:oMath>"#;
        assert_eq!(extract_readable_math(nobar), r"\substack{i=1 \\ i≠j}");

        // Round-trip newly compiled expressions back through extract_readable_math
        let compiled_braket =
            compile_latex_to_omml(r"\left\langle \psi \middle| \phi \right\rangle", false).unwrap();
        assert_eq!(extract_readable_math(&compiled_braket), r"\left⟨ψ|φ\right⟩");

        let compiled_box = compile_latex_to_omml(r"\boxed{x^2 + y^2}", false).unwrap();
        assert_eq!(extract_readable_math(&compiled_box), r"\boxed{x^2+y^2}");

        let compiled_pre = compile_latex_to_omml(r"\prescript{n}{k}{C}", false).unwrap();
        assert_eq!(extract_readable_math(&compiled_pre), r"\prescript{n}{k}{C}");

        let compiled_sub =
            compile_latex_to_omml(r"\sum_{\substack{i=1 \\ j=2}} a_{ij}", false).unwrap();
        assert_eq!(
            extract_readable_math(&compiled_sub),
            r"\sum_{\substack{i=1 \\ j=2}} a_{ij}"
        );

        let compiled_scr =
            compile_latex_to_omml(r"\mathsf{T} + \mathfrak{g} + \mathtt{id}", false).unwrap();
        assert_eq!(
            extract_readable_math(&compiled_scr),
            r"\mathsf{T}+\mathfrak{g}+\mathtt{id}"
        );
    }

    #[test]
    fn extracts_m_sty_and_new_constructs_round_trip() {
        let styled =
            compile_latex_to_omml(r"\mathbf{A} + \boldsymbol{\beta} + \mathrm{max}", false)
                .unwrap();
        assert_eq!(
            extract_readable_math(&styled),
            r"\mathbf{A}+\boldsymbol{β}+\mathrm{max}"
        );

        let nested = compile_latex_to_omml(r"\mathrm{a+\mathbf{b}}", false).unwrap();
        let extracted_nested = extract_readable_math(&nested);
        assert_eq!(extracted_nested, r"\mathrm{a+}\mathbf{b}");
        assert_eq!(
            compile_latex_to_omml(&extracted_nested, false).unwrap(),
            nested
        );

        let raw_sty = concat!(
            r#"<m:oMath>"#,
            r#"<m:r><m:rPr><m:sty m:val="b"/></m:rPr><m:t>v</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>+</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="bi"/></m:rPr><m:t>ω</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>eff</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(
            extract_readable_math(raw_sty),
            r"\mathbf{v}+\boldsymbol{ω}\mathrm{eff}"
        );

        let delta = compile_latex_to_omml(r"\Delta x + 1", false).unwrap();
        assert_eq!(extract_readable_math(&delta), "Δx+1");

        let split_xml =
            compile_latex_to_omml(r"\begin{split} a &= b \\ &= c \end{split}", true).unwrap();
        assert_eq!(
            extract_readable_math(&split_xml),
            r"\begin{aligned} a&=b \\ &=c \end{aligned}"
        );

        let gather_xml =
            compile_latex_to_omml(r"\begin{gather} x = 1 \\ y = 2 \end{gather}", true).unwrap();
        assert_eq!(
            extract_readable_math(&gather_xml),
            r"\begin{aligned} x=1 \\ y=2 \end{aligned}"
        );

        let small_mat = compile_latex_to_omml(
            r"\left(\begin{smallmatrix} a & b \\ c & d \end{smallmatrix}\right)",
            false,
        )
        .unwrap();
        assert_eq!(
            extract_readable_math(&small_mat),
            r"\begin{pmatrix} a & b \\ c & d \end{pmatrix}"
        );

        let num_aligned =
            compile_latex_to_omml(r"\begin{aligned} a &= 1 \\ b &= 2 \end{aligned} #(1)", true)
                .unwrap();
        let num_aligned_s = extract_readable_math(&num_aligned);
        assert!(
            !num_aligned_s.contains(r"\begin{aligned}"),
            "got: {num_aligned_s}"
        );
        assert!(num_aligned_s.contains(" ; "), "got: {num_aligned_s}");
        assert!(
            num_aligned_s.contains(r"#\left(1\right)"),
            "got: {num_aligned_s}"
        );
    }

    #[test]
    fn decodes_xml_entities_and_numeric_char_refs_in_attributes() {
        let angle_xml = compile_latex_to_omml(r"\left< x \right>", false).unwrap();
        assert_eq!(extract_readable_math(&angle_xml), r"\left<x\right>");

        let vec_xml = r#"<m:oMath><m:acc><m:accPr><m:chr m:val="&#x20D7;"/></m:accPr><m:e><m:r><m:t>v</m:t></m:r></m:e></m:acc></m:oMath>"#;
        assert_eq!(extract_readable_math(vec_xml), r"\vec{v}");

        let sum_xml = r#"<m:oMath><m:nary><m:naryPr><m:chr m:val="&#x2211;"/></m:naryPr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:nary></m:oMath>"#;
        assert_eq!(extract_readable_math(sum_xml), r"\sum x");

        let overbrace_xml = r#"<m:oMath><m:groupChr><m:groupChrPr><m:chr m:val="&#x23DE;"/><m:pos m:val="top"/></m:groupChrPr><m:e><m:r><m:t>a+b</m:t></m:r></m:e></m:groupChr></m:oMath>"#;
        assert_eq!(extract_readable_math(overbrace_xml), r"\overbrace{a+b}");

        let braket_ncr = r#"<m:oMath><m:d><m:dPr><m:begChr m:val="&#x27E8;"/><m:endChr m:val="&#x27E9;"/></m:dPr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:d></m:oMath>"#;
        assert_eq!(extract_readable_math(braket_ncr), r"\left⟨x\right⟩");

        let rpr_ncr = r#"<m:oMath><m:r><m:rPr><m:nor m:val="&#x30;"/><m:sty m:val="&#x62;"/></m:rPr><m:t>v</m:t></m:r></m:oMath>"#;
        assert_eq!(extract_readable_math(rpr_ncr), r"\mathbf{v}");

        let bad_entity = r#"<m:oMath><m:d><m:dPr><m:begChr m:val="&bogus;"/></m:dPr><m:e><m:r><m:t>x</m:t></m:r></m:e></m:d></m:oMath>"#;
        assert!(matches!(
            try_extract_readable_math(bad_entity),
            Err(OmmlError::XmlParse(_))
        ));
    }

    #[test]
    fn omits_empty_or_whitespace_only_superscripts_and_subscripts() {
        let blank_sup = concat!(
            r#"<m:oMath>"#,
            r#"<m:sSup><m:e><m:r><m:t>u</m:t></m:r></m:e><m:sup><m:r><m:t xml:space="preserve"> </m:t></m:r></m:sup></m:sSup>"#,
            r#"</m:oMath>"#,
        );
        let extracted_u = extract_readable_math(blank_sup);
        assert_eq!(extracted_u, "u");
        assert!(compile_latex_to_omml(&extracted_u, false).is_ok());

        let blank_sub = concat!(
            r#"<m:oMath>"#,
            r#"<m:sSub><m:e><m:r><m:t>v</m:t></m:r></m:e><m:sub><m:r><m:t xml:space="preserve">  </m:t></m:r></m:sub></m:sSub>"#,
            r#"</m:oMath>"#,
        );
        let extracted_v = extract_readable_math(blank_sub);
        assert_eq!(extracted_v, "v");
        assert!(compile_latex_to_omml(&extracted_v, false).is_ok());

        let partial_sub_sup = concat!(
            r#"<m:oMath>"#,
            r#"<m:sSubSup><m:e><m:r><m:t>x</m:t></m:r></m:e><m:sub><m:r><m:t>i</m:t></m:r></m:sub><m:sup><m:r><m:t xml:space="preserve"> </m:t></m:r></m:sup></m:sSubSup>"#,
            r#"</m:oMath>"#,
        );
        let extracted_x = extract_readable_math(partial_sub_sup);
        assert_eq!(extracted_x, "x_i");
        assert!(compile_latex_to_omml(&extracted_x, false).is_ok());

        let blank_nary_sup = concat!(
            r#"<m:oMath>"#,
            r#"<m:nary><m:naryPr><m:chr m:val="∑"/></m:naryPr><m:sub><m:r><m:t>i=1</m:t></m:r></m:sub><m:sup><m:r><m:t xml:space="preserve"> </m:t></m:r></m:sup><m:e><m:r><m:t>a</m:t></m:r></m:e></m:nary>"#,
            r#"</m:oMath>"#,
        );
        let extracted_sum = extract_readable_math(blank_nary_sup);
        assert_eq!(extracted_sum, r"\sum_{i=1} a");
        assert!(compile_latex_to_omml(&extracted_sum, false).is_ok());
    }

    #[test]
    fn extracts_linear_fraction_with_slash() {
        let lin_frac = concat!(
            r#"<m:oMath>"#,
            r#"<m:f><m:fPr><m:type m:val="lin"/></m:fPr>"#,
            r#"<m:num><m:r><m:t>a</m:t></m:r></m:num>"#,
            r#"<m:den><m:r><m:t>b</m:t></m:r></m:den>"#,
            r#"</m:f>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(extract_readable_math(lin_frac), "a/b");

        let bar_frac = concat!(
            r#"<m:oMath>"#,
            r#"<m:f><m:fPr><m:type m:val="bar"/></m:fPr>"#,
            r#"<m:num><m:r><m:t>a</m:t></m:r></m:num>"#,
            r#"<m:den><m:r><m:t>b</m:t></m:r></m:den>"#,
            r#"</m:f>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(extract_readable_math(bar_frac), r"\frac{a}{b}");
    }

    #[test]
    fn round_trips_prime_dots_bmod_circ_and_separates_digits_ops_delims_from_mathrm() {
        let x_prime = compile_latex_to_omml(r"x^{\prime}", false).unwrap();
        let x_prime_ext = extract_readable_math(&x_prime);
        assert_eq!(x_prime_ext, "x^′");
        assert_eq!(compile_latex_to_omml(&x_prime_ext, false).unwrap(), x_prime);

        let uv_prime = compile_latex_to_omml(r"u^{\prime}v^{\prime}", false).unwrap();
        let uv_prime_ext = extract_readable_math(&uv_prime);
        assert_eq!(uv_prime_ext, "u^′v^′");
        assert_eq!(
            compile_latex_to_omml(&uv_prime_ext, false).unwrap(),
            uv_prime
        );

        let dots = compile_latex_to_omml(r"a_1 + \dots + a_n", false).unwrap();
        let dots_ext = extract_readable_math(&dots);
        assert_eq!(dots_ext, "a_1+…+a_n");
        assert_eq!(compile_latex_to_omml(&dots_ext, false).unwrap(), dots);

        let bmod = compile_latex_to_omml(r"17 \bmod 5", false).unwrap();
        let bmod_ext = extract_readable_math(&bmod);
        assert_eq!(bmod_ext, r"17 \bmod 5");
        assert_eq!(compile_latex_to_omml(&bmod_ext, false).unwrap(), bmod);

        let circ = compile_latex_to_omml(r"f \circ g + 90^{\circ}", false).unwrap();
        let circ_ext = extract_readable_math(&circ);
        assert_eq!(circ_ext, "f∘g+90^∘");
        assert_eq!(compile_latex_to_omml(&circ_ext, false).unwrap(), circ);

        let hours = compile_latex_to_omml(r"s=1\text{–}12\ \mathrm{h}", false).unwrap();
        assert_eq!(extract_readable_math(&hours), r"s=1\text{–}12 \mathrm{h}");

        let pressure = compile_latex_to_omml(r"p_0=1000\ \mathrm{hPa}", false).unwrap();
        assert_eq!(extract_readable_math(&pressure), r"p_0=1000 \mathrm{hPa}");

        let foo = compile_latex_to_omml(r"\mathrm{FOO}(\phi)", false).unwrap();
        let foo_ext = extract_readable_math(&foo);
        assert_eq!(foo_ext, r"\mathrm{FOO}(φ)");
        assert_eq!(compile_latex_to_omml(&foo_ext, false).unwrap(), foo);

        // Coalesced <m:sty m:val="p"/> runs as saved by Word must still keep digits,
        // binary operators, and delimiters outside \mathrm{...}.
        let coalesced_hours = concat!(
            r#"<m:oMath>"#,
            r#"<m:r><m:t>s</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>=1</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:nor/></m:rPr><m:t>–</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>12 h</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(
            extract_readable_math(coalesced_hours),
            r"s=1\text{–}12 \mathrm{h}"
        );

        let coalesced_pressure = concat!(
            r#"<m:oMath>"#,
            r#"<m:sSub><m:e><m:r><m:t>p</m:t></m:r></m:e><m:sub><m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>0</m:t></m:r></m:sub></m:sSub>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>=1000 hPa</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(
            extract_readable_math(coalesced_pressure),
            r"p_0=1000 \mathrm{hPa}"
        );

        let coalesced_foo = concat!(
            r#"<m:oMath>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>FOO(</m:t></m:r>"#,
            r#"<m:r><m:t>φ</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>)</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(extract_readable_math(coalesced_foo), r"\mathrm{FOO}(φ)");

        // Valid \mathrm{...} groupings remain intact.
        let valid_groupings = concat!(
            r#"<m:oMath>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>CO2</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>+</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>m/s</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>+</m:t></m:r>"#,
            r#"<m:r><m:rPr><m:sty m:val="p"/></m:rPr><m:t>PM2.5</m:t></m:r>"#,
            r#"</m:oMath>"#,
        );
        assert_eq!(
            extract_readable_math(valid_groupings),
            r"\mathrm{CO2}+\mathrm{m/s}+\mathrm{PM2.5}"
        );
    }

    #[test]
    fn extracts_compound_and_scripted_bases_with_braces() {
        let sum_sq = compile_latex_to_omml(r"{a+b}^2", false).unwrap();
        let sum_sq_ext = extract_readable_math(&sum_sq);
        assert_eq!(sum_sq_ext, "{a+b}^2");
        assert_eq!(compile_latex_to_omml(&sum_sq_ext, false).unwrap(), sum_sq);

        let nested_sup = compile_latex_to_omml(r"{x^y}^z", false).unwrap();
        let nested_sup_ext = extract_readable_math(&nested_sup);
        assert_eq!(nested_sup_ext, "{x^y}^z");
        assert_eq!(
            compile_latex_to_omml(&nested_sup_ext, false).unwrap(),
            nested_sup
        );

        let chained_sup = compile_latex_to_omml(r"a^b^c", false).unwrap();
        let chained_sup_ext = extract_readable_math(&chained_sup);
        assert_eq!(chained_sup_ext, "{a^b}^c");
        assert_eq!(
            compile_latex_to_omml(&chained_sup_ext, false).unwrap(),
            chained_sup
        );

        let compound_sub_sup = compile_latex_to_omml(r"{a+b}_0^2", false).unwrap();
        let compound_sub_sup_ext = extract_readable_math(&compound_sub_sup);
        assert_eq!(compound_sub_sup_ext, "{a+b}_0^2");
        assert_eq!(
            compile_latex_to_omml(&compound_sub_sup_ext, false).unwrap(),
            compound_sub_sup
        );

        let lin_base = concat!(
            r#"<m:oMath><m:sSup><m:e>"#,
            r#"<m:f><m:fPr><m:type m:val="lin"/></m:fPr><m:num><m:r><m:t>a</m:t></m:r></m:num><m:den><m:r><m:t>b</m:t></m:r></m:den></m:f>"#,
            r#"</m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(lin_base), "{a/b}^2");
    }

    #[test]
    fn extracts_multi_primes_sub_sup_primes_and_sqrt_nary_degree() {
        let u_dprime = compile_latex_to_omml(r"u''", false).unwrap();
        let u_dprime_ext = extract_readable_math(&u_dprime);
        assert_eq!(u_dprime_ext, "u''");
        assert_eq!(
            compile_latex_to_omml(&u_dprime_ext, false).unwrap(),
            u_dprime
        );

        let u_tprime = compile_latex_to_omml(r"u'''", false).unwrap();
        let u_tprime_ext = extract_readable_math(&u_tprime);
        assert_eq!(u_tprime_ext, "u'''");
        assert_eq!(
            compile_latex_to_omml(&u_tprime_ext, false).unwrap(),
            u_tprime
        );

        let u_sub_prime = compile_latex_to_omml(r"u_1'", false).unwrap();
        let u_sub_prime_ext = extract_readable_math(&u_sub_prime);
        assert_eq!(u_sub_prime_ext, "u_1'");
        assert_eq!(
            compile_latex_to_omml(&u_sub_prime_ext, false).unwrap(),
            u_sub_prime
        );

        let u_prime_sub = compile_latex_to_omml(r"u'_1", false).unwrap();
        assert_eq!(extract_readable_math(&u_prime_sub), "u_1'");

        let u_sub_dprime = compile_latex_to_omml(r"u_1''", false).unwrap();
        let u_sub_dprime_ext = extract_readable_math(&u_sub_dprime);
        assert_eq!(u_sub_dprime_ext, "u_1''");
        assert_eq!(
            compile_latex_to_omml(&u_sub_dprime_ext, false).unwrap(),
            u_sub_dprime
        );

        let u_uni_sub_prime = compile_latex_to_omml("u_1′", false).unwrap();
        let u_uni_sub_prime_ext = extract_readable_math(&u_uni_sub_prime);
        assert_eq!(u_uni_sub_prime_ext, "u_1^′");
        assert_eq!(
            compile_latex_to_omml(&u_uni_sub_prime_ext, false).unwrap(),
            u_uni_sub_prime
        );

        let u_uni_dprime = compile_latex_to_omml(r"u^{\prime\prime}", false).unwrap();
        let u_uni_dprime_ext = extract_readable_math(&u_uni_dprime);
        assert_eq!(u_uni_dprime_ext, "u^{′′}");
        assert_eq!(
            compile_latex_to_omml(&u_uni_dprime_ext, false).unwrap(),
            u_uni_dprime
        );

        let u_dbl_prime_char = compile_latex_to_omml("u″", false).unwrap();
        let u_dbl_prime_char_ext = extract_readable_math(&u_dbl_prime_char);
        assert_eq!(u_dbl_prime_char_ext, "u^″");
        assert_eq!(
            compile_latex_to_omml(&u_dbl_prime_char_ext, false).unwrap(),
            u_dbl_prime_char
        );

        let bare_nary_sup = concat!(
            r#"<m:oMath><m:sSup><m:e>"#,
            r#"<m:nary><m:naryPr><m:chr m:val="∑"/><m:subHide m:val="1"/><m:supHide m:val="1"/></m:naryPr><m:e/></m:nary>"#,
            r#"</m:e><m:sup><m:r><m:t>2</m:t></m:r></m:sup></m:sSup></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(bare_nary_sup), r"{\sum}^2");

        let sqrt_sum = compile_latex_to_omml(r"\sqrt[\sum_{i=1}^n a_i]{x}", false).unwrap();
        assert_eq!(
            extract_readable_math(&sqrt_sum),
            r"\sqrt[\sum_{i=1}^n a_i]{x}"
        );
    }

    #[test]
    fn respects_st_on_off_variants_on_subhide_suphide_and_deghide() {
        let nary_implicit_and_true = concat!(
            r#"<m:oMath><m:nary><m:naryPr><m:chr m:val="∑"/><m:subHide/><m:supHide m:val="true"/></m:naryPr>"#,
            r#"<m:sub><m:r><m:t>i=1</m:t></m:r></m:sub><m:sup><m:r><m:t>n</m:t></m:r></m:sup><m:e><m:r><m:t>x</m:t></m:r></m:e>"#,
            r#"</m:nary></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(nary_implicit_and_true), r"\sum x");

        let nary_on_and_false = concat!(
            r#"<m:oMath><m:nary><m:naryPr><m:chr m:val="∑"/><m:subHide m:val="on"/><m:supHide m:val="false"/></m:naryPr>"#,
            r#"<m:sub><m:r><m:t>i=1</m:t></m:r></m:sub><m:sup><m:r><m:t>n</m:t></m:r></m:sup><m:e><m:r><m:t>x</m:t></m:r></m:e>"#,
            r#"</m:nary></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(nary_on_and_false), r"\sum^n x");

        let nary_zero_and_off = concat!(
            r#"<m:oMath><m:nary><m:naryPr><m:chr m:val="∑"/><m:subHide m:val="0"/><m:supHide m:val="off"/></m:naryPr>"#,
            r#"<m:sub><m:r><m:t>i=1</m:t></m:r></m:sub><m:sup><m:r><m:t>n</m:t></m:r></m:sup><m:e><m:r><m:t>x</m:t></m:r></m:e>"#,
            r#"</m:nary></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(nary_zero_and_off), r"\sum_{i=1}^n x");

        let rad_implicit_hide = concat!(
            r#"<m:oMath><m:rad><m:radPr><m:degHide/></m:radPr>"#,
            r#"<m:deg><m:r><m:t>3</m:t></m:r></m:deg><m:e><m:r><m:t>x</m:t></m:r></m:e>"#,
            r#"</m:rad></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(rad_implicit_hide), r"\sqrt{x}");

        let rad_true_hide = concat!(
            r#"<m:oMath><m:rad><m:radPr><m:degHide m:val="TRUE"/></m:radPr>"#,
            r#"<m:deg><m:r><m:t>3</m:t></m:r></m:deg><m:e><m:r><m:t>x</m:t></m:r></m:e>"#,
            r#"</m:rad></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(rad_true_hide), r"\sqrt{x}");

        let rad_false_show = concat!(
            r#"<m:oMath><m:rad><m:radPr><m:degHide m:val="false"/></m:radPr>"#,
            r#"<m:deg><m:r><m:t>3</m:t></m:r></m:deg><m:e><m:r><m:t>x</m:t></m:r></m:e>"#,
            r#"</m:rad></m:oMath>"#,
        );
        assert_eq!(extract_readable_math(rad_false_show), r"\sqrt[3]{x}");
    }
}
