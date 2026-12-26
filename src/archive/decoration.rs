//! The reference names that `git log --decorate` shows for a commit.
use std::sync::atomic::AtomicBool;

use super::{Error, object};
use crate::refs::{RefName, Target};
use crate::{ObjectId, ObjectKind, Objects, PeelFailure, PeelLimits, Repository};

/// Joins `commit`'s decorations as `%D` prints them, such as `HEAD -> main, tag: v1`.
///
/// `HEAD` comes first and absorbs the branch it names. The other references follow in reverse
/// name order.
pub(super) fn decorations(
    repository: &Repository,
    objects: &Objects,
    commit: ObjectId,
) -> Result<Vec<u8>, Error> {
    let references = repository.references().map_err(object)?;
    let mut names: Vec<Vec<u8>> = Vec::new();
    if objects.shallow_roots().contains(commit) {
        names.push(b"grafted".to_vec());
    }

    let mut head_branch = None;
    if references.resolve(&RefName::HEAD).map_err(object)?.id == Some(commit) {
        let mut name = b"HEAD".to_vec();
        if let Some(Target::Symbolic(target)) = references.read(&RefName::HEAD).map_err(object)?
            && let Some(branch) = target.as_bytes().strip_prefix(b"refs/heads/")
        {
            name.extend_from_slice(b" -> ");
            name.extend_from_slice(branch);
            head_branch = Some(target);
        }
        names.push(name);
    }

    let replaced = format!("refs/replace/{commit}");
    let mut listed = references.list().map_err(object)?;
    listed.sort_by(|a, b| b.name.as_bytes().cmp(a.name.as_bytes()));
    for reference in listed {
        let full = reference.name.as_bytes();
        if full.starts_with(b"refs/replace/") {
            if full == replaced.as_bytes() {
                names.push(b"replaced".to_vec());
            }
            continue;
        }
        if head_branch.as_ref() == Some(&reference.name) {
            continue;
        }

        let id = match &reference.target {
            Target::Direct(id) => Some(*id),
            Target::Symbolic(_) => references.resolve(&reference.name).map_err(object)?.id,
        };
        let Some(id) = id else { continue };
        let peeled = match objects.peel(id, PeelLimits::default(), &AtomicBool::new(false)) {
            Ok(peeled) => peeled,
            Err(error) if matches!(*error.source, PeelFailure::Missing) => continue,
            Err(error) => return Err(object(error)),
        };
        if peeled.kind == ObjectKind::Commit && peeled.target == commit {
            names.push(display_name(full, !peeled.tags.is_empty()));
        }
    }
    Ok(names.join(b", ".as_slice()))
}

fn display_name(full: &[u8], annotated: bool) -> Vec<u8> {
    let short = [&b"refs/tags/"[..], b"refs/heads/", b"refs/remotes/"]
        .iter()
        .find_map(|prefix| full.strip_prefix(*prefix))
        .unwrap_or(full);
    if annotated || full.starts_with(b"refs/tags/") {
        [b"tag: ", short].concat()
    } else {
        short.to_vec()
    }
}
