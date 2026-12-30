//! Edits of a `flake.nix` as text: an input's URL replaced where it stands,
//! or its `url` swapped for a `follows` and back, for `swl experiment
//! start`, the end of an experiment in a consumer and promote's flip. The
//! callers evaluate the declarations again afterwards, and stop for a hand
//! edit when any other declaration changed.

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
    the_one(text, input, all)
}

/// The only offset in `all`, or of several the only one on a line of `text`
/// that names `input`.
fn the_one(text: &str, input: &str, all: Vec<usize>) -> Option<usize> {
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

/// `text` with `input`'s attribute `from` (name, string value) replaced by
/// `to`. Of several such attributes, the one on a line that names `input`
/// is taken; `None` when there is no single match.
pub(crate) fn replace_attr(
    text: &str,
    input: &str,
    from: (&str, &str),
    to: (&str, &str),
) -> Option<String> {
    let quoted = format!("\"{}\"", from.1);
    // Where the attribute's name begins, for a value at `at`.
    let begins = |at: usize| {
        let name = text[..at].trim_end().strip_suffix('=')?.trim_end();
        let begin = name.strip_suffix(from.0)?;
        let whole = begin
            .chars()
            .next_back()
            .is_none_or(|c| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '\'')));
        whole.then_some(begin.len())
    };
    let all = text
        .match_indices(&quoted)
        .map(|(at, _)| at)
        .filter(|at| begins(*at).is_some())
        .collect();
    let at = the_one(text, input, all)?;
    let mut out = text.to_string();
    out.replace_range(
        begins(at)?..at + quoted.len(),
        &format!("{} = \"{}\"", to.0, to.1),
    );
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

    #[test]
    fn a_follows_and_a_url_are_replaced_for_one_another() {
        let idle = "{\n  common.url = \"u\";\n  common-next.follows = \"common\";\n  \
                    x.inputs.c.follows = \"common\";\n}\n";
        let running = idle.replace(
            "common-next.follows = \"common\"",
            "common-next.url = \"v\"",
        );
        let (follows, url) = (("follows", "common"), ("url", "v"));
        assert_eq!(
            replace_attr(idle, "common-next", follows, url).unwrap(),
            running
        );
        assert_eq!(
            replace_attr(&running, "common-next", url, follows).unwrap(),
            idle
        );
        assert_eq!(replace_attr(idle, "common-next-x", follows, url), None);
        let set = "{ inputs.common-next = {\n  follows=\"common\";\n}; description = \"common\"; }";
        assert_eq!(
            replace_attr(set, "common-next", follows, url).unwrap(),
            set.replace("follows=\"common\"", "url = \"v\"")
        );
        let other = "{ my-url = \"v\"; }";
        assert_eq!(replace_attr(other, "common-next", url, follows), None);
    }
}
