//! Where tests put files they need for a moment.
//!
//! Under the build folder (`target/test-scratch`), not the system's temp
//! folder, so a clean of the build takes leftovers with it. Set
//! `KIROCREW_SCRATCH` to put them somewhere else.

use std::path::{Path, PathBuf};

/// The folder scratch files go in. It exists when this returns.
pub fn root() -> PathBuf {
    let root = std::env::var_os("KIROCREW_SCRATCH")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("CARGO_TARGET_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"))
                .join("test-scratch")
        });
    std::fs::create_dir_all(&root).expect("create the scratch folder");
    root
}

/// A folder of one test's own. Removed, with all that is in it, when the
/// test lets go of it — also when the test fails.
#[derive(Debug)]
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(label: &str) -> Self {
        let path = root().join(format!("{label}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create a test's scratch folder");
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
