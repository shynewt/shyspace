//! Writing the samples kept beside each reader, which every later version
//! must keep reading the same way.

use std::{fs::OpenOptions, io::Write};

/// Writes a sample, never over one already kept: a kept sample that stops
/// reading is a change to look into, not one to write again.
pub(crate) fn write_new_sample(path: &str, bytes: &[u8]) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap_or_else(|error| panic!("writing {path}: {error}"));
    file.write_all(bytes).unwrap();
}
