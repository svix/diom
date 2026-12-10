use std::{
    io::{Read, Write},
    str::FromStr,
};

use anyhow::{Context, Error, Result};
use serde::{Serialize, de::DeserializeOwned};

mod format;

use self::format::PrettyFormatter;
use crate::CliContext;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct JsonOf<T>(T);

impl<T: DeserializeOwned> FromStr for JsonOf<T> {
    type Err = Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let input = if s == "-" {
            let mut stdin = std::io::stdin().lock();
            let mut input = String::new();
            stdin
                .read_to_string(&mut input)
                .context("Error reading stdin for '-' argument")?;
            input
        } else if let Some(filename) = s.strip_prefix("@") {
            fs_err::read_to_string(filename).context(format!("Error reading {filename}"))?
        } else {
            s.to_owned()
        };

        Ok(JsonOf(serde_json::from_str(&strip_json_comments(&input))?))
    }
}

/// Removes `//` line comments and `/* */` block comments so a JSONC body can be
/// parsed as strict JSON.
///
/// Comment markers inside string literals are left untouched, and newlines
/// inside comments are preserved so parse-error line numbers still line up with
/// the original input.
fn strip_json_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }

        match c {
            '"' => {
                in_string = true;
                out.push(c);
            }
            // Line comment: drop everything up to (but not including) the line
            // ending, which may be LF, CRLF or a lone CR.
            '/' if chars.peek() == Some(&'/') => {
                chars.next();
                while chars
                    .peek()
                    .is_some_and(|&next| !matches!(next, '\n' | '\r'))
                {
                    chars.next();
                }
            }
            // Block comment: replace with a single space (a comment acts as a
            // token separator, like whitespace), keeping newlines.
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                out.push(' ');
                while let Some(inner) = chars.next() {
                    if inner == '\n' {
                        out.push('\n');
                    } else if inner == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => out.push(c),
        }
    }

    out
}

impl<T> JsonOf<T> {
    pub(crate) fn into_inner(self) -> T {
        self.0
    }
}

fn write_json_output<T>(val: &T, context: &CliContext) -> std::io::Result<()>
where
    T: Serialize,
{
    let mut stdout = std::io::stdout().lock();
    if context.compact_output {
        let mut serializer = serde_json::Serializer::new(&mut stdout);
        val.serialize(&mut serializer)?;
    } else {
        let mut serializer =
            serde_json::Serializer::with_formatter(&mut stdout, PrettyFormatter::default());
        val.serialize(&mut serializer)?;
    }
    writeln!(stdout)
}

pub(crate) fn print_json_output<T>(val: &T, context: &CliContext) -> Result<()>
where
    T: Serialize,
{
    match write_json_output(val, context) {
        Ok(_) => Ok(()),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::BrokenPipe) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use std::io::Write;

    use super::*;

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct Pair {
        a: u32,
        b: u32,
    }

    #[derive(Debug, Deserialize, PartialEq, Eq)]
    struct Note {
        url: String,
        note: String,
    }

    fn parse<T: DeserializeOwned>(s: &str) -> T {
        JsonOf::<T>::from_str(s).unwrap().into_inner()
    }

    #[test]
    fn plain_json_is_unchanged() {
        let input = r#"{"a": 1, "b": 2}"#;
        assert_eq!(strip_json_comments(input), input);
        assert_eq!(parse::<Pair>(input), Pair { a: 1, b: 2 });
    }

    #[test]
    fn strips_line_comments() {
        let input = "{\n  \"a\": 1 // trailing\n  ,\"b\": 2 // another\n}";
        assert_eq!(parse::<Pair>(input), Pair { a: 1, b: 2 });
    }

    #[test]
    fn strips_line_comments_with_carriage_returns() {
        let crlf = "{\r\n  \"a\": 1, // trailing\r\n  \"b\": 2\r\n}";
        let cr = "{\r  \"a\": 1, // trailing\r  \"b\": 2\r}";
        assert_eq!(parse::<Pair>(crlf), Pair { a: 1, b: 2 });
        assert_eq!(parse::<Pair>(cr), Pair { a: 1, b: 2 });
    }

    #[test]
    fn strips_block_comments() {
        let input = "{ /* leading */ \"a\": 1, \"b\": /* inline */ 2 }";
        assert_eq!(parse::<Pair>(input), Pair { a: 1, b: 2 });
    }

    #[test]
    fn block_comments_separate_tokens() {
        // A comment is a token separator, so this must not turn into `[60]`.
        assert_eq!(strip_json_comments("[6/*c*/0]"), "[6 0]");
        JsonOf::<Vec<u32>>::from_str("[6/*c*/0]").unwrap_err();
    }

    #[test]
    fn keeps_comment_markers_inside_strings() {
        let input = r#"{"url": "https://example.com", "note": "a /* b */ c"}"#;
        assert_eq!(strip_json_comments(input), input);
        assert_eq!(
            parse::<Note>(input),
            Note {
                url: "https://example.com".to_owned(),
                note: "a /* b */ c".to_owned(),
            },
        );
    }

    #[test]
    fn handles_escaped_quote_before_comment() {
        let input = r#"{"a": "b\"// not a comment"}"#;
        assert_eq!(strip_json_comments(input), input);
    }

    #[test]
    fn preserves_line_numbers_in_block_comments() {
        let input = "{\n/* one\ntwo */\n\"a\": nope\n}";
        // Error should point at line 4, where the invalid token actually is.
        let err = JsonOf::<Pair>::from_str(input).unwrap_err();
        assert!(err.to_string().contains("line 4"), "got: {err}");
    }

    #[test]
    fn reads_from_a_file() -> Result<()> {
        let mut file = tempfile::NamedTempFile::new()?;
        file.as_file_mut().write_all(b"{\"a\": 1, \"b\": 2}\n")?;
        let input = format!("@{}", file.path().display());
        let value: Pair = parse(&input);
        assert_eq!(value, Pair { a: 1, b: 2 });
        Ok(())
    }

    #[test]
    fn returns_nice_errors_from_a_file() -> Result<()> {
        let path = "/this/path/does/not/exist";
        let input = format!("@{path}");
        let err = JsonOf::<Pair>::from_str(&input).expect_err("Should return a nice error");
        assert!(err.to_string().contains(path));
        Ok(())
    }
}
