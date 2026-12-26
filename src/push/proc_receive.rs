//! Which pushed references `receive.procReceiveRefs` hands to a `proc-receive` hook.

use super::{PushCommand, PushFailure};
use crate::Repository;

/// The parsed `receive.procReceiveRefs` entries of a receiving repository.
pub(super) struct ProcReceiveRefs<'r>(Vec<Entry<'r>>);

/// One `[<modifiers>:]<prefix>` entry.
struct Entry<'r> {
    create: bool,
    modify: bool,
    delete: bool,
    /// Whether the entry names the references outside `prefix`.
    negated: bool,
    prefix: &'r [u8],
}

impl<'r> ProcReceiveRefs<'r> {
    pub(super) fn parse(repository: &'r Repository) -> Result<Self, PushFailure> {
        repository
            .config()
            .values("receive", None, "procreceiverefs")
            .map(|value| {
                // Git refuses every push when an entry has no value.
                value.map(Entry::parse).ok_or(PushFailure::Unsupported(
                    "receive.procReceiveRefs without a value",
                ))
            })
            .collect::<Result<_, _>>()
            .map(Self)
    }

    /// Whether Git would hand `command` to the hook instead of updating the reference itself.
    pub(super) fn includes(&self, command: &PushCommand) -> bool {
        self.0.iter().any(|entry| entry.includes(command))
    }
}

impl<'r> Entry<'r> {
    /// Parses a value as Git does: unknown modifiers are ignored, and modifiers that name no action
    /// match nothing.
    fn parse(value: &'r [u8]) -> Self {
        let (modifiers, mut prefix) = match value.iter().position(|&byte| byte == b':') {
            Some(colon) => (&value[..colon], &value[colon + 1..]),
            None => (&b"amd"[..], value),
        };
        while let Some(shorter) = prefix.strip_suffix(b"/") {
            prefix = shorter;
        }
        Self {
            create: modifiers.contains(&b'a'),
            modify: modifiers.contains(&b'm'),
            delete: modifiers.contains(&b'd'),
            negated: modifiers.contains(&b'!'),
            prefix,
        }
    }

    fn includes(&self, command: &PushCommand) -> bool {
        let applies = if command.deletes() {
            self.delete
        } else if command.expected.is_none() {
            self.create
        } else {
            self.modify
        };
        let inside = command
            .name
            .as_bytes()
            .strip_prefix(self.prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b"/"));
        applies && inside != self.negated
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ObjectId;
    use crate::refs::RefName;

    /// Expected values come from pushing to Git 2.56.1 with a `proc-receive` hook installed.
    #[rstest::rstest]
    #[case::prefix("refs/for", "refs/for/x", true)]
    #[case::whole_name("refs/for", "refs/for", true)]
    #[case::trailing_slash("refs/for/", "refs/for/x", true)]
    #[case::partial_component("refs/heads/ma", "refs/heads/main", false)]
    #[case::no_refs_shorthand("heads", "refs/heads/main", false)]
    #[case::case_sensitive("REFS/heads", "refs/heads/main", false)]
    #[case::empty("", "refs/heads/main", false)]
    #[case::create_only("a:refs/heads", "refs/heads/main", true)]
    #[case::modify_only("m:refs/heads", "refs/heads/main", false)]
    #[case::negated_inside("!a:refs/heads", "refs/heads/main", false)]
    #[case::negated_outside("!a:refs/heads", "refs/for/x", true)]
    #[case::negated_everything("!a:", "refs/heads/main", true)]
    #[case::negation_without_action("!:refs/heads", "refs/for/x", false)]
    #[case::negation_without_colon("!refs/heads", "refs/for/x", false)]
    #[case::unknown_modifier("z:refs/heads", "refs/heads/main", false)]
    #[case::uppercase_modifier("A:refs/heads", "refs/heads/main", false)]
    #[case::second_colon("a:b:refs/heads", "refs/heads/main", false)]
    fn entry_includes_a_created_reference_as_git_does(
        #[case] entry: &str,
        #[case] name: &str,
        #[case] expected: bool,
    ) {
        let name = RefName::new(name).unwrap();
        let command = PushCommand::new(name, None, ObjectId::Sha1([1; 20]));
        assert_eq!(Entry::parse(entry.as_bytes()).includes(&command), expected);
    }

    #[rstest::rstest]
    #[case::created("a:refs", None, [2; 20], true)]
    #[case::modified("m:refs", Some([1; 20]), [2; 20], true)]
    #[case::deleted("d:refs", Some([1; 20]), [0; 20], true)]
    #[case::modified_is_not_created("ad:refs", Some([1; 20]), [2; 20], false)]
    #[case::deleted_is_not_modified("am:refs", Some([1; 20]), [0; 20], false)]
    fn entry_modifiers_select_the_action(
        #[case] entry: &str,
        #[case] old: Option<[u8; 20]>,
        #[case] new: [u8; 20],
        #[case] expected: bool,
    ) {
        let name = RefName::new("refs/heads/main").unwrap();
        let command = PushCommand::new(name, old.map(ObjectId::Sha1), ObjectId::Sha1(new));
        assert_eq!(Entry::parse(entry.as_bytes()).includes(&command), expected);
    }
}
