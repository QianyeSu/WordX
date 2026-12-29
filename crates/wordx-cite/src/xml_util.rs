//! Crate-private XML QName helpers shared across `wordx-cite`.

/// Returns the local name portion of an XML QName (after the last `:`),
/// or the entire string if no prefix separator is present.
#[inline]
pub(crate) fn local_name(raw: &str) -> &str {
    match raw.rfind(':') {
        Some(pos) => &raw[pos + 1..],
        None => raw,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_local_name_from_qnames() {
        assert_eq!(local_name("csl:style"), "style");
        assert_eq!(local_name("xml:lang"), "lang");
        assert_eq!(local_name("style"), "style");
        assert_eq!(local_name("a:b:name"), "name");
        assert_eq!(local_name("prefix:"), "");
        assert_eq!(local_name(""), "");
    }
}
