//! Addresses as plain data: display name plus email, with the parsing rules the mail
//! screens need before the MIME crate is involved.

use std::collections::BTreeMap;

/// A person as the screen shows them. `name` is absent for a bare address.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

impl Address {
    pub fn email_only(email: impl Into<String>) -> Self {
        Self { name: None, email: email.into() }
    }

    pub fn named(name: impl Into<String>, email: impl Into<String>) -> Self {
        Self { name: Some(name.into()), email: email.into() }
    }

    /// `Ada Lovelace <ada@example.com>`, or just the address when there is no useful name.
    pub fn display(&self) -> String {
        match &self.name {
            Some(name) if !name.is_empty() && normalize(name) != normalize(&self.email) => {
                format!("{} <{}>", name, self.email)
            }
            _ => self.email.clone(),
        }
    }

    pub fn matches(&self, email: &str) -> bool {
        normalize(&self.email) == normalize(email)
    }
}

/// Comparison key for every address the screen holds.
pub fn normalize(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

/// Reads an address-list header such as `"Doe, Jane" <jane@example.com>, bob@example.com`.
///
/// Commas inside a quoted display name, and commas inside angle brackets, do not separate
/// entries. An entry without an `@` is dropped: it is a fragment, not an address.
pub fn parse_address_list(header: &str) -> Vec<Address> {
    let mut parts: Vec<String> = Vec::new();
    let mut buf = String::new();
    let mut quoted = false;
    let mut depth = 0usize;

    for ch in header.chars() {
        match ch {
            '"' => {
                quoted = !quoted;
                buf.push(ch);
            }
            '<' if !quoted => {
                depth += 1;
                buf.push(ch);
            }
            '>' if !quoted => {
                depth = depth.saturating_sub(1);
                buf.push(ch);
            }
            ',' if !quoted && depth == 0 => parts.push(std::mem::take(&mut buf)),
            c => buf.push(c),
        }
    }
    parts.push(buf);

    let mut out = Vec::new();
    for raw in parts {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        match split_angle(part) {
            Some((name, email)) if email.contains('@') => {
                out.push(Address { name, email });
            }
            None if part.contains('@') => {
                out.push(Address::email_only(strip_mailto(part)));
            }
            _ => {}
        }
    }
    out
}

fn split_angle(part: &str) -> Option<(Option<String>, String)> {
    let open = part.find('<')?;
    let close = part.rfind('>')?;
    if close < open {
        return None;
    }
    let name = part[..open].trim().trim_matches('"').trim();
    let email = part[open + 1..close].trim().to_string();
    let name = if name.is_empty() { None } else { Some(name.to_string()) };
    Some((name, email))
}

fn strip_mailto(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.len() >= 7 && trimmed[..7].eq_ignore_ascii_case("mailto:") {
        trimmed[7..].trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// Splits a paste box into candidate addresses: commas, semicolons and whitespace.
pub fn split_address_input(input: &str) -> Vec<String> {
    input
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Tells the compose form which pasted addresses were usable, so the rejected ones can be
/// reported instead of silently dropped.
pub fn partition_addresses(input: &str) -> (Vec<Address>, Vec<String>) {
    let mut accepted = Vec::new();
    let mut rejected = Vec::new();
    for chunk in split_address_input(input) {
        let mut parsed = parse_address_list(&chunk);
        if parsed.len() == 1 {
            accepted.push(parsed.remove(0));
        } else {
            rejected.push(chunk);
        }
    }
    (accepted, rejected)
}

/// Email addresses that came with a display name, so a reply keeps "Ann" instead of an
/// anonymous mailbox. Keys are normalized; a name identical to the address is not a name.
#[derive(Debug, Clone, Default)]
pub struct NameDirectory(BTreeMap<String, String>);

impl NameDirectory {
    pub fn new() -> Self {
        Self(BTreeMap::new())
    }

    pub fn remember(&mut self, address: &Address) {
        if let Some(name) = &address.name {
            if !name.is_empty() && normalize(name) != normalize(&address.email) {
                self.0.insert(normalize(&address.email), name.clone());
            }
        }
    }

    pub fn name_for(&self, email: &str) -> Option<&str> {
        self.0.get(&normalize(email)).map(String::as_str)
    }

    /// Turns typed text into an address, restoring a known display name when the text is a
    /// bare address.
    pub fn resolve(&self, text: &str) -> Address {
        let parsed = parse_address_list(text);
        if let Some(address) = parsed.first() {
            if address.name.is_some() {
                return address.clone();
            }
            match self.name_for(&address.email) {
                Some(name) => return Address::named(name, address.email.clone()),
                None => return address.clone(),
            }
        }
        Address::email_only(text.trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_with_a_name_displays_both() {
        let address = Address::named("Ann", "ann@example.com");
        assert_eq!(address.display(), "Ann <ann@example.com>");
    }

    #[test]
    fn an_address_whose_name_is_the_email_displays_the_email_once() {
        let address = Address::named("ANN@example.com", "ann@example.com");
        assert_eq!(address.display(), "ann@example.com");
    }

    #[test]
    fn a_quoted_name_with_a_comma_stays_one_address() {
        let list = parse_address_list("\"Doe, Jane\" <jane@x.com>, bob@y.com");
        assert_eq!(
            list,
            vec![
                Address::named("Doe, Jane", "jane@x.com"),
                Address::email_only("bob@y.com"),
            ]
        );
    }

    #[test]
    fn a_bare_address_needs_no_angle_brackets() {
        assert_eq!(parse_address_list("bob@y.com"), vec![Address::email_only("bob@y.com")]);
    }

    #[test]
    fn a_mailto_prefix_is_removed() {
        assert_eq!(parse_address_list("mailto:bob@y.com"), vec![Address::email_only("bob@y.com")]);
    }

    #[test]
    fn a_fragment_without_an_at_sign_is_not_an_address() {
        assert!(parse_address_list("Bob, jane@x.com").len() == 1);
    }

    #[test]
    fn pasted_addresses_split_on_every_separator() {
        let (accepted, rejected) = partition_addresses("a@x.com; b@x.com, c@x.com d@x.com junk");
        let emails: Vec<&str> = accepted.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(emails, vec!["a@x.com", "b@x.com", "c@x.com", "d@x.com"]);
        assert_eq!(rejected, vec!["junk"]);
    }

    #[test]
    fn the_directory_returns_a_name_case_insensitively() {
        let mut directory = NameDirectory::new();
        directory.remember(&Address::named("Ann", "ann@x.com"));
        assert_eq!(directory.name_for("ANN@x.com"), Some("Ann"));
        assert_eq!(directory.name_for("zed@x.com"), None);
    }

    #[test]
    fn typing_a_known_address_restores_its_name() {
        let mut directory = NameDirectory::new();
        directory.remember(&Address::named("Ann", "ann@x.com"));
        assert_eq!(directory.resolve("ANN@x.com"), Address::named("Ann", "ANN@x.com"));
        assert_eq!(directory.resolve("zed@x.com"), Address::email_only("zed@x.com"));
    }

    #[test]
    fn a_typed_angle_address_keeps_the_name_the_user_wrote() {
        let directory = NameDirectory::new();
        assert_eq!(directory.resolve("\"Bob\" <bob@x.com>"), Address::named("Bob", "bob@x.com"));
    }
}
