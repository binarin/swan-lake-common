//! Edits of a `flake.nix` as text: an input's URL string replaced where
//! its declaration stands, for `swl experiment start`, the end of an
//! experiment in a consumer and promote's flip. The callers evaluate the
//! declarations again afterwards, and stop for a hand edit when anything
//! but that URL changed.

/// Whether `name` stands in `line` as a whole name (an attribute such as
/// `common-next` in `common-next.url = …`, not `common-next-x`).
fn names(line: &str, name: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\'');
    line.match_indices(name).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + name.len()..].chars().next();
        !before.is_some_and(part) && !after.is_some_and(part)
    })
}

/// Where `text` (a `flake.nix`) has `input`'s declared `url`, quoted: the
/// byte offset of the one occurrence, or else of the one on a line that
/// names `input` (`common-next.url = "…";` beside `common.url = "…";`
/// with the same URL); `None` when that does not tell.
pub(crate) fn url_at(text: &str, input: &str, url: &str) -> Option<usize> {
    let quoted = format!("\"{url}\"");
    let all: Vec<usize> = text.match_indices(&quoted).map(|(at, _)| at).collect();
    if let [one] = all.as_slice() {
        return Some(*one);
    }
    let line_of = |at: usize| {
        let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        &text[start..end]
    };
    match all
        .into_iter()
        .filter(|at| names(line_of(*at), input))
        .collect::<Vec<_>>()
        .as_slice()
    {
        [one] => Some(*one),
        _ => None,
    }
}

/// `text` with `input`'s declared URL `old` replaced by `new` where
/// [`url_at`] finds it; `None` when it does not tell.
pub(crate) fn replace_url(text: &str, input: &str, old: &str, new: &str) -> Option<String> {
    let at = url_at(text, input, old)?;
    let mut out = text.to_string();
    out.replace_range(at..at + old.len() + 2, &format!("\"{new}\""));
    Some(out)
}

/// Why [`replace_url`] found no place for `input`'s `url`.
pub(crate) fn not_found(input: &str, url: &str) -> String {
    format!(
        "flake.nix does not have \"{url}\" once, nor once on a line that names {input}, where \
         {input} is declared"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inputs_url_is_found_on_its_line() {
        let flake = "{\n  common.url = \"github:o/c/cur\";\n  common-next.url = \"github:o/c/cur\";\n  common-next-x.url = \"github:o/c/cur\";\n}\n";
        let at = url_at(flake, "common-next", "github:o/c/cur").unwrap();
        assert!(flake[..at].ends_with("common-next.url = "), "{at}");
        assert!(url_at(flake, "common-next-x", "github:o/c/cur").is_some());
        assert_eq!(url_at(flake, "common-next-y", "github:o/c/cur"), None);
        let one = "{ inputs.common-next = { url = \"github:o/c/cur\"; }; }";
        assert_eq!(url_at(one, "common-next", "github:o/c/cur"), Some(31));
        assert!(names("inputs.common-next.url", "common-next"));
        assert!(!names("inputs.common-next-x.url", "common-next"));
        assert!(!names("common-next.url", "common"));
    }

    #[test]
    fn a_url_is_replaced_once_where_it_stands() {
        let flake = "{\n  common.url = \"u\";\n  common-next.url = \"u\";\n}\n";
        assert_eq!(
            replace_url(flake, "common-next", "u", "v").unwrap(),
            "{\n  common.url = \"u\";\n  common-next.url = \"v\";\n}\n"
        );
        assert_eq!(replace_url(flake, "zw", "u", "v"), None);
    }
}
