use std::path::Path;

/// The ledger segment names and their durable bytes in name order.
pub fn log(root: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let ledger = std::fs::read_dir(root.join("ledgers"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.join("log").is_dir())
        .expect("the ledger");
    let mut files: Vec<_> = std::fs::read_dir(ledger.join("log"))
        .unwrap()
        .map(Result::unwrap)
        .filter(|entry| entry.file_type().unwrap().is_file())
        .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
        .collect();
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    assert!(!files.is_empty());
    files
}
