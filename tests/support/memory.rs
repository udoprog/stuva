use std::path::{Path, PathBuf};

use terrarium::{Filesystem, Memory};

pub trait MemoryExt {
    fn list(&self, dir: impl AsRef<Path>) -> Vec<PathBuf>;
}

impl MemoryExt for Memory {
    fn list(&self, dir: impl AsRef<Path>) -> Vec<PathBuf> {
        Filesystem::from(self.clone()).list(dir)
    }
}

impl MemoryExt for Filesystem {
    fn list(&self, dir: impl AsRef<Path>) -> Vec<PathBuf> {
        fn visit(fs: &Filesystem, dir: &Path, out: &mut Vec<PathBuf>) {
            let entries = match fs.read_dir(dir) {
                Ok(entries) => entries,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
                Err(error) => panic!("{}: {error}", dir.display()),
            };
            for entry in entries {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    visit(fs, &entry.path(), out);
                } else {
                    out.push(entry.path());
                }
            }
        }
        let mut out = Vec::new();
        visit(self, dir.as_ref(), &mut out);
        out.sort();
        out
    }
}
