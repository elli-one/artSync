//! The golden files of the FFS import must be valid artsync jobs.

use std::path::Path;

use artsync_config::{DeleteMode, FilterSyntax, SymlinkMode, load_tree};

#[test]
fn ffs_expected_files_are_valid_jobs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/ffs-expected");
    let tree = load_tree(&root);
    assert!(tree.errors.is_empty(), "{:#?}", tree.errors);

    let ids: Vec<_> = tree.jobs.iter().map(|j| j.id()).collect();
    assert_eq!(
        ids,
        [
            "Disk-Backup/Disk-ai",
            "Disk-Backup/Disk-games",
            "NAS-Backup/NAS-development",
            "USB-Backup/USB-games",
            "USB-Backup/USB-photos",
        ]
    );
    for e in &tree.jobs {
        assert_eq!(e.job.filter.syntax, FilterSyntax::Ffs, "{}", e.id());
        assert_eq!(e.job.delete.mode, DeleteMode::Delete, "{}", e.id());
        assert_eq!(e.job.behaviour.symlinks, SymlinkMode::Skip, "{}", e.id());
        assert!(e.job.enabled);
    }
}
