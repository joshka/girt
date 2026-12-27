//! `girt bundle`: move references and their history in a single file.

use std::collections::{BTreeSet, HashSet};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use clap_complete::ArgValueCompleter;
use color_eyre::eyre::{Result, WrapErr as _, bail};
use girt::bundle::{self, Bundle, CreateLimits, Limits, Reference};
use girt::fetch::FetchLimits;
use girt::refs::RefName;
use girt::revision::{Base, Range, Resolver, Revision};
use girt::{HistoryLimits, ObjectId, ObjectKind, Objects, PeelLimits, Repository};

use crate::common::{resolve_ref, stdout};
use crate::{Context, complete};

/// Write, check and list bundle files.
#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Write references and their history to a file (like `git bundle create`).
    ///
    /// `main` bundles a branch with its whole history. `v1..main` leaves out what `v1` contains,
    /// and the bundle then needs a repository that has it. Each included revision must name a
    /// ref, because the bundle records refs. A ref whose commit is left out is not recorded.
    ///
    /// The file is replaced only once the new bundle is complete. The pack is built in memory,
    /// from up to 1 GiB of objects.
    Create {
        /// Bundle file to write.
        file: PathBuf,
        /// Include every ref and HEAD.
        #[arg(long)]
        all: bool,
        /// Refs and ranges to include, and `^<rev>` to leave history out.
        #[arg(
            required_unless_present = "all",
            value_name = "REV",
            add = ArgValueCompleter::new(complete::revisions)
        )]
        revisions: Vec<String>,
    },
    /// Check that a bundle can be used in this repository (like `git bundle verify`).
    ///
    /// Fails when the repository lacks a commit the bundle builds on. Unlike Git, girt also reads
    /// the whole pack, so a damaged file fails here.
    Verify {
        /// Bundle file to check.
        file: PathBuf,
    },
    /// List the refs a bundle contains as `<id> <ref>` (like `git bundle list-heads`).
    ListHeads {
        /// Bundle file to read.
        file: PathBuf,
    },
}

pub fn run(command: Command, context: &Context) -> Result<ExitCode> {
    match command {
        Command::Create {
            file,
            all,
            revisions,
        } => create(&file, all, &revisions, context),
        Command::Verify { file } => verify(&file, context),
        Command::ListHeads { file } => list_heads(&file),
    }
}

fn create(file: &Path, all: bool, revisions: &[String], context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let objects = repository.objects()?;
    let selected = Selected::new(&repository, &objects, all, revisions)?;
    let contents = selected.contents(&objects)?;
    if contents.references.is_empty() {
        bail!("nothing to bundle: every ref is left out by the excluded history");
    }

    let bytes = bundle::create(
        &objects,
        &contents.references,
        &contents.prerequisites,
        CreateLimits::default(),
        &AtomicBool::new(false),
    )
    .wrap_err("building the bundle")?;
    replace_file(file, &bytes).wrap_err_with(|| format!("writing {}", file.display()))?;
    Ok(ExitCode::SUCCESS)
}

fn verify(file: &Path, context: &Context) -> Result<ExitCode> {
    let repository = context.repository()?;
    let limits = FetchLimits::trusted();
    let header = Limits::default();
    let bytes = read_file(
        file,
        limits
            .max_pack_bytes
            .saturating_add(header.max_header_bytes),
    )?;
    let bundle = parse(file, &bytes)?;

    if bundle.object_format() != repository.object_format() {
        bail!("the bundle and this repository use different object formats");
    }

    let objects = repository.objects()?;
    let mut complete = true;
    for id in bundle.prerequisites() {
        if !objects.contains(*id)? {
            eprintln!("missing prerequisite commit {id}");
            complete = false;
        }
    }
    if !complete {
        return Ok(ExitCode::FAILURE);
    }
    bundle
        .verify(&repository, limits, &AtomicBool::new(false))
        .wrap_err_with(|| format!("verifying {}", file.display()))?;

    let mut out = stdout();
    writeln!(
        out,
        "{}: ok (refs: {}, prerequisite commits: {})",
        file.display(),
        bundle.references().len(),
        bundle.prerequisites().len()
    )?;
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

fn list_heads(file: &Path) -> Result<ExitCode> {
    let header = read_file(file, Limits::default().max_header_bytes)?;
    let mut out = stdout();
    for reference in parse(file, &header)?.references() {
        write!(out, "{} ", reference.id)?;
        out.write_all(reference.name.as_bytes())?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(ExitCode::SUCCESS)
}

/// The refs the command line includes and the commits whose history it leaves out.
#[derive(Default)]
struct Selected {
    included: Vec<(RefName, ObjectId)>,
    excluded: Vec<ObjectId>,
}

/// What the bundle will contain.
struct Contents {
    references: Vec<Reference>,
    prerequisites: Vec<ObjectId>,
}

impl Selected {
    fn new(
        repository: &Repository,
        objects: &Objects,
        all: bool,
        revisions: &[String],
    ) -> Result<Self> {
        let mut selected = Self::default();
        if all {
            selected.include_all(repository)?;
        }
        let resolver = Resolver::new(repository, objects)?;
        let commit = |revision: &Revision| -> Result<_> {
            Ok(resolver.resolve_to(revision, ObjectKind::Commit)?)
        };
        for text in revisions {
            let include = |revision: &Revision| {
                included_ref(&resolver, revision)
                    .wrap_err_with(|| format!("including the end of `{text}`"))
            };
            match text.parse::<Range>()? {
                Range::Include(revision) => selected.included.push(include(&revision)?),
                Range::Exclude(revision) => selected.excluded.push(commit(&revision)?),
                Range::Between { from, to } => {
                    selected.excluded.push(commit(&from)?);
                    selected.included.push(include(&to)?);
                }
                Range::Symmetric { left, right } => {
                    let bases = objects.merge_bases_with(
                        commit(&left)?,
                        commit(&right)?,
                        HistoryLimits::trusted(),
                    )?;
                    selected.excluded.extend(bases);
                    selected.included.push(include(&left)?);
                    selected.included.push(include(&right)?);
                }
                other => bail!("unsupported range {other:?}"),
            }
        }
        Ok(selected)
    }

    /// Every ref in name order, then HEAD, as Git orders them.
    fn include_all(&mut self, repository: &Repository) -> Result<()> {
        let references = repository.references()?;
        let mut names: Vec<_> = references
            .list()
            .wrap_err("listing references")?
            .into_iter()
            .map(|reference| reference.name)
            .collect();
        names.sort();
        names.push(RefName::HEAD);
        for name in names {
            if let Some(id) = resolve_ref(&references, &name)? {
                self.included.push((name, id));
            }
        }
        Ok(())
    }

    /// Drops refs whose commit is left out, and finds the commits the remaining history builds on.
    fn contents(self, objects: &Objects) -> Result<Contents> {
        let limits = HistoryLimits::trusted();
        let left_out: HashSet<_> = objects
            .walk_with(&self.excluded, limits)
            .wrap_err("walking the excluded history")?
            .into_iter()
            .collect();

        let mut contents = Contents {
            references: Vec::new(),
            prerequisites: Vec::new(),
        };
        let mut names = BTreeSet::new();
        let mut prerequisites = BTreeSet::new();
        let mut tips = Vec::new();
        for (name, id) in self.included {
            if left_out.contains(&id) || !names.insert(name.clone()) {
                continue;
            }
            contents.references.push(Reference::new(name, id));
            let peeled = objects.peel(id, PeelLimits::default(), &AtomicBool::new(false))?;
            if left_out.contains(&peeled.target) {
                // An annotated tag of a commit that is left out.
                prerequisites.insert(peeled.target);
            } else if peeled.kind == ObjectKind::Commit {
                tips.push(peeled.target);
            }
        }
        for id in objects
            .walk_with(&tips, limits)
            .wrap_err("walking history")?
        {
            if left_out.contains(&id) {
                continue;
            }
            let commit = objects.read_commit(id)?;
            let parents = commit.parents().iter().copied();
            prerequisites.extend(parents.filter(|parent| left_out.contains(parent)));
        }
        contents.prerequisites = prerequisites.into_iter().collect();
        Ok(contents)
    }
}

/// The ref a revision names, such as `main` or `HEAD` but not `main~1`.
fn included_ref(resolver: &Resolver<'_>, revision: &Revision) -> Result<(RefName, ObjectId)> {
    let plain = revision.steps().is_empty() && revision.path().is_none();
    let name = match revision.base() {
        Base::Head if plain => "HEAD",
        Base::Name(name) if plain => name,
        _ => bail!("not a ref, and a bundle records refs"),
    };
    match resolver.expand_ref(name)? {
        Some(found) => Ok(found),
        None => bail!("no ref named {name}, and a bundle records refs"),
    }
}

fn parse<'a>(file: &Path, bytes: &'a [u8]) -> Result<Bundle<'a>> {
    Bundle::parse(bytes).wrap_err_with(|| format!("reading {}", file.display()))
}

/// Reads at most `max` bytes.
fn read_file(file: &Path, max: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(file)
        .and_then(|opened| opened.take(max as u64).read_to_end(&mut bytes))
        .wrap_err_with(|| format!("reading {}", file.display()))?;
    Ok(bytes)
}

/// Writes a new file beside `file` and renames it into place.
fn replace_file(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".{}.tmp", std::process::id()));
    let temporary = PathBuf::from(name);
    let mut new = File::create_new(&temporary)?;
    let written = new.write_all(bytes).and_then(|()| new.sync_all());
    drop(new);
    let written = written.and_then(|()| std::fs::rename(&temporary, file));
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}
