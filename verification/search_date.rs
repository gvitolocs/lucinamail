// The search contract (C01): a date is YYYY-MM-DD. A day-first value is
// rejected. A quoted operator stays one text term, so the colon is not an operator.
use vstd::prelude::*;

verus! {

pub fn is_digit(c: u8) -> (ok: bool)
    ensures ok == (b'0' <= c && c <= b'9')
{
    b'0' <= c && c <= b'9'
}

pub fn is_yyyy_mm_dd(s: &[u8]) -> (ok: bool)
    ensures
        ok ==> s.len() == 10,
        ok ==> s[4] == b'-' && s[7] == b'-',
{
    s.len() == 10 && s[4] == b'-' && s[7] == b'-' && is_digit(s[0]) && is_digit(s[1])
        && is_digit(s[2]) && is_digit(s[3]) && is_digit(s[5]) && is_digit(s[6])
        && is_digit(s[8]) && is_digit(s[9])
}

/// A day-first date has its first dash at index 2. That is not YYYY-MM-DD,
/// whose first dash is at index 4.
pub fn day_first_is_rejected(s: &[u8]) -> (rejected: bool)
    requires
        s.len() == 10,
        s[2] == b'-',
        s[4] != b'-',
    ensures
        rejected,
{
    !is_yyyy_mm_dd(s)
}

/// A space inside one quoted span does not end the term. The span has a
/// quote at each end and no quote in between, which is how `"from:not-an-operator"`
/// stays a single text term.
pub fn unquoted_spaces(s: &[u8]) -> (spaces: u64)
    requires
        s.len() >= 2,
        s[0] == b'"',
        s[s.len() - 1] == b'"',
        forall|j: int| 1 <= j < s.len() - 1 ==> #[trigger] s[j] != b'"',
    ensures
        spaces == 0,
{
    let mut spaces: u64 = 0;
    let mut i: usize = 0;
    let mut quoted = false;
    while i < s.len()
        invariant
            i <= s.len(),
            spaces == 0,
            quoted == (i > 0 && i < s.len()),
            s.len() >= 2,
            s[0] == b'"',
            s[s.len() - 1] == b'"',
            forall|j: int| 1 <= j < s.len() - 1 ==> #[trigger] s[j] != b'"',
        decreases s.len() - i,
    {
        let c = s[i];
        if c == b'"' {
            quoted = !quoted;
        } else if c == b' ' && !quoted {
            spaces = spaces + 1;
        }
        i = i + 1;
    }
    spaces
}

} // verus!

fn main() {}
