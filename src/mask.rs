//! Error text, masked: what an error says about the code (index, field, table,
//! rule, expected type) without what it says about the person (submitted
//! values, record ids, addresses, tokens).
//!
//! SurrealDB's messages are the main case. Checked against a v4.0.1 server:
//!
//! | SurrealDB said | Masked |
//! | --- | --- |
//! | Database index `email_u` already contains 'jane@example.com', with record `person:jane` | Database index `email_u` already contains '…', with record `person:…` |
//! | Found 'Jane Doe, 555-0142' for field `email`, with record `person:bad`, but field must conform to: string::is_email($value) | Found '…' for field `email`, with record `person:…`, but field must conform to: string::is_email($value) |
//! | Couldn't coerce value for field `age` of `person:typed`: Expected `none \| int` but found `'forty two'` | … of `person:…`: Expected `none \| int` but found `'…'` |

/// The longest masked text kept; the start of an error says what it is.
const MAX_LEN: usize = 300;

/// Masks quoted values, record ids, email addresses, URLs past their host,
/// numbers of four or more digits and long token-like words.
pub fn mask_error(text: &str) -> String {
    let quoted = mask_quotes(text);
    let mut out = String::with_capacity(quoted.len());
    for (index, word) in quoted.split(' ').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        out.push_str(&mask_word(word));
    }
    if out.chars().count() > MAX_LEN {
        out = out.chars().take(MAX_LEN).collect::<String>() + "…";
    }
    out
}

/// '…' and "…" for quoted text, `table:…` for record ids in backticks (a
/// `fn::name` or other backticked identifier stays).
fn mask_quotes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut previous: Option<char> = None;
    while let Some(c) = chars.next() {
        // A quote right after a letter or digit is an apostrophe ("Couldn't").
        let apostrophe = c == '\'' && previous.is_some_and(|p| p.is_alphanumeric());
        previous = Some(c);
        match c {
            '\'' if apostrophe => out.push(c),
            '\'' | '"' => {
                let inner: String = chars.by_ref().take_while(|&next| next != c).collect();
                if c == '\'' && inner.starts_with("fn::") && is_identifier_path(&inner) {
                    out.push('`');
                    out.push_str(&inner);
                    out.push('`');
                } else {
                    out.push(c);
                    out.push('…');
                    out.push(c);
                }
            }
            '`' => {
                let inner: String = chars.by_ref().take_while(|&next| next != '`').collect();
                out.push('`');
                out.push_str(&mask_backticked(&inner));
                out.push('`');
            }
            _ => out.push(c),
        }
    }
    out
}

fn is_identifier_path(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':')
}

/// `user:abc123` is a record (its id masked); `fn::x`, `email_u` and type
/// names like `none | int` are schema and stay.
fn mask_backticked(inner: &str) -> String {
    if let Some((table, rest)) = inner.split_once(':')
        && !table.is_empty()
        && table.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !rest.starts_with(':')
        && !rest.is_empty()
    {
        return format!("{table}:…");
    }
    mask_quotes_inside(inner)
}

/// A backticked span can itself hold a quoted value: `'forty two'`.
fn mask_quotes_inside(inner: &str) -> String {
    if inner.contains('\'') || inner.contains('"') {
        mask_quotes(inner)
    } else {
        inner.to_owned()
    }
}

fn mask_word(word: &str) -> String {
    let core = word.trim_matches(|c: char| matches!(c, ',' | '.' | ';' | ':' | '(' | ')'));
    if core.is_empty() {
        return word.to_owned();
    }
    let masked = if let Some((scheme, rest)) = core.split_once("://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        let host = host.rsplit('@').next().unwrap_or(host);
        let tail = if rest.len() > host.len() { "/…" } else { "" };
        format!("{scheme}://{host}{tail}")
    } else if core.contains('@') && core.contains('.') {
        "…@…".to_owned()
    } else if longest_digit_run(core) >= 4 || is_token(core) {
        "…".to_owned()
    } else {
        return word.to_owned();
    };
    word.replacen(core, &masked, 1)
}

fn longest_digit_run(word: &str) -> usize {
    word.split(|c: char| !c.is_ascii_digit())
        .map(str::len)
        .max()
        .unwrap_or(0)
}

/// A word of 16 or more letters and digits, mixing both: a token, a key or a
/// generated id rather than a word of the message.
fn is_token(word: &str) -> bool {
    word.len() >= 16
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        && word.chars().any(|c| c.is_ascii_digit())
        && word.chars().any(|c| c.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::mask_error;

    #[test]
    fn surrealdb_errors_keep_the_schema_and_lose_the_values() {
        for (raw, masked) in [
            (
                "Database index `email_u` already contains 'jane.doe@example.com', with record `person:jane`",
                "Database index `email_u` already contains '…', with record `person:…`",
            ),
            (
                "Found 'Jane Doe, 555-0142' for field `email`, with record `person:bad`, but field must conform to: string::is_email($value)",
                "Found '…' for field `email`, with record `person:…`, but field must conform to: string::is_email($value)",
            ),
            (
                "Database record `person:jane` already exists",
                "Database record `person:…` already exists",
            ),
            (
                "Couldn't coerce value for field `age` of `person:typed`: Expected `none | int` but found `'forty two'`",
                "Couldn't coerce value for field `age` of `person:…`: Expected `none | int` but found `'…'`",
            ),
            (
                "Function 'fn::nope' not found: The function 'fn::nope' does not exist",
                "Function `fn::nope` not found: The function `fn::nope` does not exist",
            ),
        ] {
            assert_eq!(mask_error(raw), masked, "{raw}");
        }
    }

    #[test]
    fn other_errors_lose_addresses_urls_numbers_and_tokens() {
        assert_eq!(
            mask_error(
                "error sending request for url (https://api.example.com/v3/movie?api_key=abc123def456ghi789)"
            ),
            "error sending request for url (https://api.example.com/…)"
        );
        assert_eq!(
            mask_error("no account for jane@example.com"),
            "no account for …@…"
        );
        assert_eq!(mask_error("order 48213 refused"), "order … refused");
        assert_eq!(
            mask_error("bad token sk_live_51HxQzT9a8Bc7De6"),
            "bad token …"
        );
        assert_eq!(
            mask_error("connection reset by peer"),
            "connection reset by peer"
        );
    }

    #[test]
    fn long_text_is_cut() {
        let masked = mask_error(&"word ".repeat(200));
        assert!(masked.chars().count() <= 301, "{}", masked.len());
    }
}
