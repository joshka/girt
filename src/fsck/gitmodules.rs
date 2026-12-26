//! Submodule definitions that could make a consumer run a command or write outside its checkout.
//!
//! The rules were observed by running `git fsck`; `tests/fsck_gitmodules.rs` compares them again.
use super::{Finding, FindingDetail, MessageId, submodule_url};
use crate::ObjectKind;
use crate::config::{SectionName, Sink, read_untrusted};

/// Checks an object that a tree names `.gitmodules`, reporting each category once.
///
/// Entries before a syntax error are still checked, because Git interprets them too.
pub(super) fn check(kind: ObjectKind, data: &[u8], max_bytes: u64) -> Vec<Finding> {
    let mut findings = Vec::new();
    if kind != ObjectKind::Blob {
        report(&mut findings, MessageId::GitmodulesBlob, None);
        return findings;
    }
    if data.len() as u64 > max_bytes {
        report(&mut findings, MessageId::GitmodulesLarge, None);
        return findings;
    }

    // Git accepts NUL inside a name or value, where girt's parser stops. Substitute another control
    // byte, so that a NUL cannot hide the entries after it.
    let data: Vec<u8> = data
        .iter()
        .map(|&byte| if byte == 0 { 1 } else { byte })
        .collect();
    let mut submodules = Submodules::default();
    let result = read_untrusted(&data, &mut submodules);
    let mut findings = submodules.findings;
    // girt's parser skips a byte order mark, which Git rejects here.
    if result.is_err() || data.starts_with(b"\xef\xbb\xbf") {
        report(&mut findings, MessageId::GitmodulesParse, None);
    }
    findings
}

/// Checks settings as they are parsed. Collecting them would copy the submodule name into each one,
/// which lets a small file use unbounded memory.
#[derive(Default)]
struct Submodules {
    findings: Vec<Finding>,
    in_submodule: bool,
    /// The current submodule's name until its first setting, which is when Git checks it.
    unchecked_name: Option<Vec<u8>>,
}

impl Sink for Submodules {
    fn section(&mut self, name: SectionName) {
        self.in_submodule =
            name.section.eq_ignore_ascii_case(b"submodule") && name.subsection.is_some();
        self.unchecked_name = name.subsection.filter(|_| self.in_submodule);
    }

    fn variable(&mut self, _line: usize, key: Vec<u8>, value: Option<Vec<u8>>) {
        if !self.in_submodule {
            return;
        }
        if let Some(name) = self.unchecked_name.take()
            && !is_safe_name(&name)
        {
            report(&mut self.findings, MessageId::GitmodulesName, Some(&name));
        }
        if let Some(value) = value {
            check_value(&mut self.findings, &key, &value);
        }
    }
}

fn check_value(findings: &mut Vec<Finding>, key: &[u8], value: &[u8]) {
    let rejected = if key.eq_ignore_ascii_case(b"url") {
        (!submodule_url::is_safe(value)).then_some(MessageId::GitmodulesUrl)
    } else if key.eq_ignore_ascii_case(b"path") {
        value.starts_with(b"-").then_some(MessageId::GitmodulesPath)
    } else if key.eq_ignore_ascii_case(b"update") {
        value
            .starts_with(b"!")
            .then_some(MessageId::GitmodulesUpdate)
    } else {
        None
    };
    if let Some(message_id) = rejected {
        report(findings, message_id, Some(value));
    }
}

/// Whether appending `name` to the modules directory stays inside it on every platform.
fn is_safe_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name
            .split(|byte| matches!(byte, b'/' | b'\\'))
            .all(|component| component != b"..")
}

fn report(findings: &mut Vec<Finding>, message_id: MessageId, value: Option<&[u8]>) {
    if findings
        .iter()
        .any(|finding| finding.message_id == message_id)
    {
        return;
    }
    findings.push(Finding {
        message_id,
        severity: message_id.severity(false),
        detail: value.map(|value| FindingDetail::SubmoduleSetting(value.into())),
    });
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::accepted(b"[submodule \"a..b/c\"]\nurl = ../c\npath = c\nupdate = rebase\n", &[])]
    #[case::other_section(b"[other \"..\"]\nurl = -x\n", &[])]
    #[case::no_subsection(b"[submodule]\nurl = -x\n", &[])]
    #[case::header_only(b"[submodule \"..\"]\n", &[])]
    #[case::implicit_values(b"[submodule \"a\"]\nurl\npath\nupdate\n", &[])]
    #[case::name(b"[submodule \"../../x\"]\nother = 1\n", &[MessageId::GitmodulesName])]
    #[case::empty_name(b"[submodule \"\"]\nother = 1\n", &[MessageId::GitmodulesName])]
    #[case::backslash_name(b"[submodule \"a\\\\..\"]\nother = 1\n", &[MessageId::GitmodulesName])]
    #[case::url(b"[SUBMODULE \"a\"]\nURL = -x\n", &[MessageId::GitmodulesUrl])]
    #[case::overridden_url(b"[submodule \"a\"]\nurl = -x\nurl = b\n", &[MessageId::GitmodulesUrl])]
    #[case::path(b"[submodule \"a\"]\npath = -x\n", &[MessageId::GitmodulesPath])]
    #[case::update(b"[submodule \"a\"]\nupdate = !x\n", &[MessageId::GitmodulesUpdate])]
    #[case::syntax(b"[submodule\n", &[MessageId::GitmodulesParse])]
    #[case::before_syntax_error(
        b"[submodule \"a\"]\nurl = -x\n[bad\n",
        &[MessageId::GitmodulesUrl, MessageId::GitmodulesParse],
    )]
    #[case::before_first_section(b"x = 1\n[submodule \"a\"]\nurl = -x\n", &[MessageId::GitmodulesUrl])]
    #[case::after_unnamed_section(b"[.x]\n[submodule \"a\"]\nurl = -x\n", &[MessageId::GitmodulesUrl])]
    #[case::after_carriage_return(b"\r[submodule\r\"a\"]\rurl =\r-x\n", &[MessageId::GitmodulesUrl])]
    #[case::trailing_carriage_return(b"[submodule \"a\"]\nurl = https://e.com\r\r\n", &[])]
    #[case::after_byte_order_mark(
        b"\xef\xbb\xbf[submodule \"a\"]\nurl = -x\n",
        &[MessageId::GitmodulesUrl, MessageId::GitmodulesParse],
    )]
    #[case::after_nul(b"[submodule \"a\"]\nx = a\0b\nurl = -x\n", &[MessageId::GitmodulesUrl])]
    fn reports_dangerous_settings(#[case] data: &[u8], #[case] expected: &[MessageId]) {
        let findings = check(ObjectKind::Blob, data, 1024);

        let ids: Vec<_> = findings.iter().map(|finding| finding.message_id).collect();
        assert_eq!(ids, expected);
    }

    #[test]
    fn keeps_the_first_rejected_value() {
        let findings = check(
            ObjectKind::Blob,
            b"[submodule \"a\"]\nurl = -x\nurl = -y\n",
            1024,
        );

        assert_eq!(findings.len(), 1);
        assert_eq!(
            findings[0].detail,
            Some(FindingDetail::SubmoduleSetting((*b"-x").into()))
        );
    }

    #[test]
    fn rejects_only_files_above_the_size_limit() {
        assert!(check(ObjectKind::Blob, b"#234", 4).is_empty());
        assert_eq!(
            check(ObjectKind::Blob, b"#2345", 4)[0].message_id,
            MessageId::GitmodulesLarge
        );
    }

    /// Collecting the settings would need 256 GiB.
    #[test]
    fn memory_does_not_grow_with_name_length_times_settings() {
        let mut data = b"[submodule \"".to_vec();
        data.resize(512 * 1024, b'a');
        data.extend_from_slice(b"\"]\n");
        data.extend_from_slice(&b"k\n".repeat(512 * 1024));

        assert!(check(ObjectKind::Blob, &data, u64::MAX).is_empty());
    }

    #[test]
    fn rejects_a_directory() {
        assert_eq!(
            check(ObjectKind::Tree, b"", 4)[0].message_id,
            MessageId::GitmodulesBlob
        );
    }
}
