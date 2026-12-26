use std::fs;

use tempfile::TempDir;

use super::*;

#[test]
fn ends_and_whole_files_are_compared() {
    let dir = TempDir::new().unwrap();
    let size = READ_SIZE as usize + 100;
    let write = |name: &str, changed: Option<usize>| {
        let mut content = vec![1; size];
        if let Some(byte) = changed {
            content[byte] = 2;
        }
        let path = dir.path().join(name);
        fs::write(&path, content).unwrap();
        path
    };
    let base = write("base", None);
    let whole = |path: &Path| {
        hash_whole_file(path, &Arc::new(AtomicBool::new(false)))
            .unwrap()
            .unwrap()
    };
    assert_eq!(whole(&base).length, size as u64);
    assert_eq!(whole(&base), whole(&write("copy", None)));
    for (changed, at_ends) in [(0, true), (size - 1, true), (size / 2, false)] {
        let other = write("other", Some(changed));
        assert_eq!(hash_ends(&base) != hash_ends(&other), at_ends, "{changed}");
        assert_ne!(whole(&base), whole(&other), "{changed}");
    }
    hash_ends(&dir.path().join("missing")).unwrap_err();
}

#[test]
fn stopped_hashing_gives_nothing() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("file");
    fs::write(&path, "content").unwrap();
    assert!(hash_whole_file(&path, &Arc::new(AtomicBool::new(true))).is_none());
}
