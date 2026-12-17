mod slug;

pub const DEFAULT_SEPARATOR: &str = "[LF]";
pub const DEFAULT_REVERSE: bool = true;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextTransform {
    Plain,
    Upper,
    Lower,
    Capitalize,
    Sentence,
    Invert,
    Trim,
    Posixify,
    Camel,
    Ascii,
    RemoveLineFeeds,
    AddLineFeeds(u8),
    CurrentTime,
    Typoglycemia,
    Slugify,
}

pub fn separator(setting: &str) -> String {
    setting.replace("[LF]", "\r\n").replace("[lf]", "\r\n")
}

pub fn join<T: AsRef<[u8]>>(
    parts: &[Option<T>],
    separator: &[u8],
    reverse: bool,
) -> Option<Vec<u8>> {
    let mut result = None;
    for position in 0..parts.len() {
        let index = if reverse {
            parts.len() - position - 1
        } else {
            position
        };
        if let Some(part) = &parts[index] {
            let result = result.get_or_insert_with(Vec::new);
            result.extend_from_slice(part.as_ref());
            if position + 1 != parts.len() {
                result.extend_from_slice(separator);
            }
        }
    }
    result
}

impl TextTransform {
    pub fn apply(
        self,
        text: &str,
        now: &str,
        slug_separator: &str,
        mut random_index: impl FnMut(usize) -> usize,
    ) -> String {
        match self {
            Self::Plain => text.into(),
            Self::Upper => text.to_uppercase(),
            Self::Lower => text.to_lowercase(),
            Self::Capitalize | Self::Camel => capitals(text, false, self == Self::Camel),
            Self::Sentence => capitals(text, true, false),
            Self::Invert => {
                let mut result = String::new();
                for ch in text.chars() {
                    if ch.is_uppercase() {
                        result.extend(ch.to_lowercase());
                    } else {
                        result.extend(ch.to_uppercase());
                    }
                }
                result
            }
            Self::Trim => text.trim().into(),
            Self::Posixify => posixify(text.trim()),
            Self::Ascii => text.chars().filter(char::is_ascii).collect(),
            Self::RemoveLineFeeds => text.replace("\r\n", " ").replace(['\r', '\n'], " "),
            Self::AddLineFeeds(count) => format!("{text}{}", "\r\n".repeat(count.into())),
            Self::CurrentTime => format!("{text}\r\n{now}"),
            Self::Typoglycemia => {
                let mut result = String::new();
                for word in text.split(' ').filter(|word| !word.is_empty()) {
                    let mut letters: Vec<_> = word.chars().collect();
                    let end = letters
                        .iter()
                        .rposition(|ch| !matches!(ch, '.' | '!' | '?'))
                        .map_or(0, |pos| pos + 1);
                    if end > 3 {
                        for i in 1..end - 1 {
                            letters.swap(i, 1 + random_index(end - 2));
                        }
                    }
                    result.extend(letters);
                    result.push(' ');
                }
                result
            }
            Self::Slugify => slug::slugify(text, slug_separator),
        }
    }
}

fn capitals(text: &str, sentence: bool, remove_spaces: bool) -> String {
    let mut capitalize = remove_spaces;
    let mut result = String::new();
    for (index, ch) in text.to_lowercase().chars().enumerate() {
        if index == 0 && !remove_spaces {
            result.extend(ch.to_uppercase());
        } else if ch == ' ' {
            capitalize |= !sentence;
            if !remove_spaces {
                result.push(ch);
            }
        } else if sentence && matches!(ch, '.' | '!' | '?') {
            capitalize = true;
            result.push(ch);
        } else if capitalize {
            result.extend(ch.to_uppercase());
            capitalize = false;
        } else {
            result.push(ch);
        }
    }
    result
}

fn posixify(text: &str) -> String {
    let mut result = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch.is_ascii_alphabetic() && chars.clone().take(2).eq([':', '\\']) {
            chars.next();
            chars.next();
            result.push('/');
            result.push(ch.to_ascii_lowercase());
            result.push('/');
        } else {
            result.push(if ch == '\\' { '/' } else { ch });
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_separator_order_and_missing_formats() {
        let parts = [Some("new"), None, Some("old")];
        let sep = separator(DEFAULT_SEPARATOR);
        assert_eq!(
            join(&parts, sep.as_bytes(), DEFAULT_REVERSE).unwrap(),
            b"old\r\nnew"
        );
        let sep = separator(" [LF]/[lf] ");
        assert_eq!(
            join(&parts[..2], sep.as_bytes(), false).unwrap(),
            b"new \r\n/\r\n "
        );
        assert_eq!(join(&parts, b"", false).unwrap(), b"newold");
        assert_eq!(join(&[None::<String>], b"|", false), None);
    }

    #[test]
    fn applies_special_paste_transforms() {
        use TextTransform::*;
        let cases = [
            (Plain, " É\r\n ", " É\r\n "),
            (Upper, "Été α", "ÉTÉ Α"),
            (Lower, "ÉTÉ Α", "été α"),
            (Capitalize, "hELLo  wORLD", "Hello  World"),
            (Sentence, "oNE.  tWO! thrEE? four", "One.  Two! Three? Four"),
            (Sentence, " oNE. tWO!", " one. Two!"),
            (Capitalize, " oNE TWO", " one Two"),
            (Invert, "Été Α!?", "éTÉ α!?"),
            (Trim, "\r\n hello\t ", "hello"),
            (Posixify, " C:\\Users\\a D:\\b ", "/c/Users/a /d/b"),
            (Camel, "hELLo  wORLD", "HelloWorld"),
            (Ascii, "aé❄β\r\n", "a\r\n"),
            (RemoveLineFeeds, "a\r\nb\nc\rd", "a b c d"),
            (AddLineFeeds(1), "a", "a\r\n"),
            (AddLineFeeds(2), "a", "a\r\n\r\n"),
            (CurrentTime, "a", "a\r\n12/1/2026 12:00 PM"),
            (Typoglycemia, "this  word!", "tihs wrod! "),
            (Slugify, "Été & αβ!", "ete-and-ab"),
        ];
        for (mode, input, expected) in cases {
            assert_eq!(
                mode.apply(input, "12/1/2026 12:00 PM", "-", |_| 0),
                expected,
                "{mode:?}"
            );
        }
    }
}
