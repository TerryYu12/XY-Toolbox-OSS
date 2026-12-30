use std::collections::HashSet;

pub const TRANSLATION_LIMIT: usize = 5_000;

pub fn translation_ready(text: &str) -> bool {
    !text.trim().is_empty() && text.chars().nth(TRANSLATION_LIMIT).is_none()
}

pub fn preview_matches_paths<'a>(
    selected: &[String],
    reported: impl IntoIterator<Item = Option<&'a str>>,
) -> bool {
    let mut remaining = HashSet::with_capacity(selected.len());
    if selected.is_empty()
        || selected
            .iter()
            .any(|path| path.is_empty() || !remaining.insert(path.as_str()))
    {
        return false;
    }

    for path in reported {
        let Some(path) = path else { return false };
        if !remaining.remove(path) {
            return false;
        }
    }
    remaining.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translation_uses_the_same_character_unit_as_the_editor() {
        assert!(!translation_ready(""));
        assert!(!translation_ready(" \r\n\u{3000}"));
        let source = "汉🙂".repeat(TRANSLATION_LIMIT / 2);
        assert!(translation_ready(&source));
        assert!(!translation_ready(&(source + " ")));
    }

    #[test]
    fn preview_matches_exact_paths_in_any_order() {
        let paths = [r"C:\Cache\one.tmp".to_owned(), r"D:\Cache\two.tmp".to_owned()];
        let [first, second] = paths.each_ref().map(|path| Some(path.as_str()));
        assert!(preview_matches_paths(&paths, [second, first]));
        assert!(!preview_matches_paths(&paths, [first]));
        assert!(!preview_matches_paths(&paths, [first, None]));
        assert!(!preview_matches_paths(&paths, [first, first]));
        assert!(!preview_matches_paths(&paths, [first, second, second]));
        assert!(!preview_matches_paths(&paths, [first, Some(r"D:\Cache\other.tmp")]));
    }

    #[test]
    fn preview_requires_a_nonempty_unique_selection() {
        assert!(!preview_matches_paths(&[], []));
        assert!(!preview_matches_paths(&[String::new()], [Some("")]));
        let path = r"C:\Cache\one.tmp";
        let selected = [path.to_owned(), path.to_owned()];
        assert!(!preview_matches_paths(&selected, [Some(path), Some(path)]));
    }
}
