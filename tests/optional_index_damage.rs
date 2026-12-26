//! Damaged commit-graph, bitmap and multi-pack-index files must fail to parse or read safely.
//!
//! Each test changes every byte of a file written by Git in turn and corrects its checksum, so the
//! damage reaches the structural checks. A file that still parses must also read without a panic.
#[path = "support/history_git.rs"]
#[allow(dead_code)]
mod history_git;
#[path = "support/pack_git.rs"]
#[allow(dead_code)]
mod pack_git;

use std::fs;

use girt::bitmap::{BitmapIndex, ReverseIndex};
use girt::commit_graph::CommitGraph;
use girt::multi_pack_index::MultiPackIndex;
use girt::{ObjectFormat, ObjectId, ObjectKind};
use rstest::rstest;

#[rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn damaged_commit_graphs_never_panic(#[case] format: ObjectFormat) {
    let parents = [vec![], vec![0], vec![0], vec![0], vec![1, 2, 3]];
    let history = history_git::History::with_format(&parents, false, format);
    let root = history.root.path();
    let write = ["commit-graph", "write", "--reachable", "--changed-paths"];
    history_git::git(root, &write, b"");
    let bytes = fs::read(root.join("objects/info/commit-graph")).unwrap();

    damage_every_byte(&bytes, format, |damaged| {
        let Ok(graph) = CommitGraph::parse(damaged, format) else {
            return;
        };
        for commit in graph.commits() {
            graph.get(commit.id);
            graph.might_change_path(commit.id, b"file");
        }
    });
}

#[rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn damaged_bitmaps_never_panic(#[case] format: ObjectFormat) {
    let fixture = pack_git::Fixture::new(format, true, 8);
    let lookup = "pack.writeBitmapLookupTable=true";
    let repack = ["-c", lookup, "repack", "-adb"];
    pack_git::git(fixture.root.path(), &repack, b"");
    let objects = fixture.repo.objects().unwrap();
    let pack = objects.packs().next().unwrap();
    let (anchor, count) = (pack.checksum(), pack.ids().count());
    let bitmap = fs::read(pack.path().with_extension("bitmap")).unwrap();
    let reverse = fs::read(pack.path().with_extension("rev")).unwrap();

    damage_every_byte(&bitmap, format, |damaged| {
        let Ok(index) = BitmapIndex::parse(damaged, anchor, count) else {
            return;
        };
        index.type_bitmap(ObjectKind::Tree).positions().count();
        for position in index.entry_positions() {
            index.name_hash(position as usize);
            let _ = index.reachable(position);
        }
    });
    damage_every_byte(&reverse, format, |damaged| {
        let _ = ReverseIndex::parse(damaged, anchor, count);
    });
}

#[rstest]
#[case::sha1(ObjectFormat::Sha1)]
#[case::sha256(ObjectFormat::Sha256)]
fn damaged_multi_pack_indexes_never_panic(#[case] format: ObjectFormat) {
    let fixture = pack_git::Fixture::new(format, true, 8);
    let write = ["multi-pack-index", "write", "--bitmap"];
    pack_git::git(fixture.root.path(), &write, b"");
    let bytes = fs::read(fixture.root.path().join("objects/pack/multi-pack-index")).unwrap();
    let objects = fixture.repo.objects().unwrap();
    let ids: Vec<ObjectId> = objects.packs().next().unwrap().ids().collect();

    damage_every_byte(&bytes, format, |damaged| {
        let Ok(index) = MultiPackIndex::parse(damaged, format) else {
            return;
        };
        for &id in &ids {
            index.find(id);
        }
        let _ = index.verify(&objects);
    });
}

fn damage_every_byte(bytes: &[u8], format: ObjectFormat, mut read: impl FnMut(&[u8])) {
    let end = bytes.len() - format.digest_len();
    for position in 0..end {
        for value in [0, 1, bytes[position] ^ 0x80, 0xff] {
            let mut damaged = bytes.to_vec();
            damaged[position] = value;
            let checksum = checksum(&damaged[..end], format);
            damaged[end..].copy_from_slice(&checksum);
            read(&damaged);
        }
    }
}

fn checksum(content: &[u8], format: ObjectFormat) -> Vec<u8> {
    use sha1::Digest;
    match format {
        ObjectFormat::Sha1 => sha1::Sha1::digest(content).to_vec(),
        ObjectFormat::Sha256 => sha2::Sha256::digest(content).to_vec(),
        _ => panic!("unsupported fixture hash"),
    }
}
