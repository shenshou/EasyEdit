//! Strict portable-mode path policy. Application-owned writable data stays beside the executable.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
pub enum PortableError {
    #[error("cannot determine executable location: {0}")]
    ExecutablePath(#[source] io::Error),
    #[error("application executable has no parent directory")]
    MissingExecutableDirectory,
    #[error("cannot create portable directory {path}: {source}")]
    CreateDirectory {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("portable directory is not writable: {0}")]
    NotWritable(PathBuf),
}

#[derive(Debug, Clone)]
pub struct PortablePaths {
    root: PathBuf,
}

impl PortablePaths {
    pub fn beside_current_executable() -> Result<Self, PortableError> {
        let executable = env::current_exe().map_err(PortableError::ExecutablePath)?;
        let root = executable
            .parent()
            .ok_or(PortableError::MissingExecutableDirectory)?
            .to_path_buf();
        Ok(Self { root })
    }

    pub fn from_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn bin(&self) -> PathBuf {
        self.root.join("bin")
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("config")
    }

    pub fn projects(&self) -> PathBuf {
        self.root.join("projects")
    }

    pub fn logs(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn temp(&self) -> PathBuf {
        self.root.join("temp")
    }

    pub fn cache(&self) -> PathBuf {
        self.root.join("cache")
    }

    /// Creates only application-owned directories inside the portable root.
    pub fn initialize(&self) -> Result<(), PortableError> {
        for path in [
            self.bin(),
            self.config(),
            self.projects(),
            self.logs(),
            self.temp(),
            self.cache(),
        ] {
            fs::create_dir_all(&path).map_err(|source| PortableError::CreateDirectory {
                path: path.clone(),
                source,
            })?;
        }

        let probe = self.root.join(".easyedit-write-test");
        fs::write(&probe, []).map_err(|_| PortableError::NotWritable(self.root.clone()))?;
        let _ = fs::remove_file(probe);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn initializes_only_inside_selected_root() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("easyedit-portable-{nonce}"));
        let paths = PortablePaths::from_root(&root);

        paths.initialize().unwrap();

        assert!(paths.bin().is_dir());
        assert!(paths.config().is_dir());
        assert!(paths.projects().is_dir());
        assert!(paths.logs().is_dir());
        assert!(paths.temp().is_dir());
        assert!(paths.cache().is_dir());

        fs::remove_dir_all(root).unwrap();
    }
}
