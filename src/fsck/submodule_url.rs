//! Submodule URLs that Git's fsck accepts.
//!
//! This decides only what fsck reports. [`crate::submodule::Definition::validate`] is stricter and
//! guards girt's own submodule operations.

/// Whether a URL cannot be read as an option, smuggle a newline into a credential request, or name
/// no usable HTTP host.
pub(super) fn is_safe(url: &[u8]) -> bool {
    if url.starts_with(b"-") {
        return false;
    }
    if strip_step(url).is_some() {
        return !decodes_to_newline(url) && !replaces_host(url);
    }
    if let Some(url) = curl_url(url) {
        return !decodes_to_newline(url) && is_valid_url(url);
    }
    !(url.starts_with(b"git://") && decodes_to_newline(url))
}

/// Whether leading `../` steps could consume the superproject's host, leaving the rest of the URL
/// to supply another one.
fn replaces_host(url: &[u8]) -> bool {
    let mut rest = url;
    let mut parents = false;
    while let Some((parent, tail)) = strip_step(rest) {
        parents |= parent;
        rest = tail;
    }
    parents && matches!(rest.first(), Some(b':' | b'/'))
}

/// Splits a leading `./` or `../`, with either slash, and says whether it was a parent step.
fn strip_step(url: &[u8]) -> Option<(bool, &[u8])> {
    let (parent, tail) = match url.strip_prefix(b"..") {
        Some(tail) => (true, tail),
        None => (false, url.strip_prefix(b".")?),
    };
    matches!(tail.first(), Some(b'/' | b'\\')).then(|| (parent, &tail[1..]))
}

/// The URL that Git's curl helper would open, if it handles this one.
fn curl_url(url: &[u8]) -> Option<&[u8]> {
    ["http", "https", "ftp", "ftps"].iter().find_map(|scheme| {
        let rest = url.strip_prefix(scheme.as_bytes())?;
        if rest.starts_with(b"://") {
            Some(url)
        } else {
            rest.strip_prefix(b"::")
        }
    })
}

fn is_valid_url(url: &[u8]) -> bool {
    let Some(end) = url.windows(3).position(|window| window == b"://") else {
        return false;
    };
    let (scheme, rest) = (&url[..end], &url[end + 3..]);
    let valid_scheme = scheme.first().is_some_and(u8::is_ascii_alphabetic)
        && scheme
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'.' | b'-'));

    let end = rest
        .iter()
        .position(|byte| matches!(byte, b'/' | b'?' | b'#'))
        .unwrap_or(rest.len());
    let (authority, rest) = rest.split_at(end);
    let path = rest
        .split(|byte| matches!(byte, b'?' | b'#'))
        .next()
        .unwrap_or_default();

    valid_scheme
        && has_valid_escapes(url)
        && is_valid_authority(authority, scheme.eq_ignore_ascii_case(b"file"))
        && stays_below_root(path)
}

fn is_valid_authority(authority: &[u8], allow_empty_host: bool) -> bool {
    let address = match authority.iter().position(|&byte| byte == b'@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    // A colon inside an IPv6 literal does not start a port.
    let colon = address
        .iter()
        .rposition(|byte| matches!(byte, b':' | b']'))
        .filter(|&position| address[position] == b':');
    let (host, port) = match colon {
        Some(colon) => (&address[..colon], &address[colon + 1..]),
        None => (address, &b""[..]),
    };

    let named = !address.is_empty() && !address.starts_with(b":");
    (named || allow_empty_host && matches!(address, b"" | b":"))
        && host.iter().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b':' | b'[' | b']')
        })
        && is_valid_port(port)
}

fn is_valid_port(port: &[u8]) -> bool {
    port.is_empty()
        || port.iter().all(u8::is_ascii_digit)
            && std::str::from_utf8(port)
                .ok()
                .and_then(|port| port.parse::<u16>().ok())
                .is_some_and(|port| port != 0)
}

/// Whether no prefix of `path` has more `..` components than named ones.
fn stays_below_root(path: &[u8]) -> bool {
    let mut depth = 0usize;
    for component in path.split(|&byte| byte == b'/').skip(1) {
        match dots(component) {
            Some(1) => {}
            Some(2) => match depth.checked_sub(1) {
                Some(parent) => depth = parent,
                None => return false,
            },
            _ => depth += 1,
        }
    }
    true
}

/// Counts the dots in a component made only of `.` and `%2e`.
fn dots(mut component: &[u8]) -> Option<usize> {
    let mut count = 0;
    while !component.is_empty() {
        let escaped = component
            .get(..3)
            .is_some_and(|escape| escape.eq_ignore_ascii_case(b"%2e"));
        component = if escaped {
            &component[3..]
        } else {
            component.strip_prefix(b".")?
        };
        count += 1;
    }
    Some(count)
}

fn has_valid_escapes(url: &[u8]) -> bool {
    url.iter()
        .enumerate()
        .filter(|(_, byte)| **byte == b'%')
        .all(|(position, _)| {
            url.get(position + 1..position + 3)
                .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
        })
}

fn decodes_to_newline(url: &[u8]) -> bool {
    url.contains(&b'\n')
        || url
            .windows(3)
            .any(|escape| escape.eq_ignore_ascii_case(b"%0a"))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::is_safe;

    #[rstest]
    #[case::empty("", true)]
    #[case::option("-x", false)]
    #[case::scp_option("-x:y", false)]
    #[case::local("/srv/%0a", true)]
    #[case::sibling("../x", true)]
    #[case::sibling_option("./-x", true)]
    #[case::relative_newline("../%0Ax", false)]
    #[case::relative_double_escape("../%250a", true)]
    #[case::relative_bad_escape("../%zz", true)]
    #[case::child_colon("./:x", true)]
    #[case::parent_colon("../:x", false)]
    #[case::parent_slash("..//x", false)]
    #[case::mixed_steps(".\\..\\./:x", false)]
    #[case::later_colon("../a:b", true)]
    #[case::ssh("ssh://-x/%0a", true)]
    #[case::git("git://e.com/%zz", true)]
    #[case::git_newline("git://e.com/%0a", false)]
    #[case::http("https://u:p@e.com:80/a b?c#d", true)]
    #[case::scheme_case("HTTPS:///%0a", true)]
    #[case::http_newline("https://e.com/a\nb", false)]
    #[case::http_user_newline("https://u%0a@e.com/", false)]
    #[case::http_query_newline("https://e.com/?%0a", false)]
    #[case::http_escape("https://e.com/%2g", false)]
    #[case::http_no_host("https:///x", false)]
    #[case::http_only_user("https://u@/x", false)]
    #[case::http_host_byte("https://e com/x", false)]
    #[case::http_two_ats("https://u@v@e.com/x", false)]
    #[case::ipv6("https://[::1]/x", true)]
    #[case::ipv6_port("https://[::1]:80/x", true)]
    #[case::ipv6_bad_port("https://[::1]:x/x", false)]
    #[case::http_leading_colon("https://::1/x", false)]
    #[case::http_inner_colon("https://a:b:80/x", true)]
    #[case::empty_port("https://e.com:/x", true)]
    #[case::padded_port("https://e.com:065535/x", true)]
    #[case::zero_port("https://e.com:00/x", false)]
    #[case::large_port("https://e.com:65536/x", false)]
    #[case::signed_port("https://e.com:+1/x", false)]
    #[case::inner_parent("https://e.com/a/../x", true)]
    #[case::above_root("https://e.com/a/../../x", false)]
    #[case::escaped_above_root("https://e.com/%2E./x", false)]
    #[case::query_parent("https://e.com/?/../x", true)]
    #[case::helper("https::ssh://e.com/x", true)]
    #[case::helper_file("https::file:///x", true)]
    #[case::helper_file_colon("https::file://:/x", true)]
    #[case::helper_file_port("https::file://:80/x", false)]
    #[case::helper_option("https::-x", false)]
    #[case::helper_scheme("https::1a://e.com/x", false)]
    #[case::other_helper("ext::-x", true)]
    fn matches_observed_git_decisions(#[case] url: &str, #[case] expected: bool) {
        assert_eq!(is_safe(url.as_bytes()), expected);
    }
}
