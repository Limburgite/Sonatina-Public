//! Model packages and the local model store.
//!
//! A model is a directory with a `manifest.json` and the files it lists. The
//! app ships with none: each is installed on request, can be removed
//! independently, and carries its own licence statement, which the UI must
//! show before installing.

use ams_core::{Error, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub const MODEL_FORMAT: &str = "ams-model";
pub const MODEL_FORMAT_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelFile {
    pub name: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelLicense {
    pub code: String,
    /// Licence of the weights, or `UNCLEAR` when the publisher grants none.
    pub weights: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelManifest {
    pub format: String,
    pub format_version: u32,
    pub id: String,
    pub name: String,
    /// What the model does, e.g. `separation`.
    pub task: String,
    /// How the host must drive it, e.g. `htdemucs-core`.
    pub architecture: String,
    #[serde(default)]
    pub sources: Vec<String>,
    pub sample_rate: u32,
    pub channels: u16,
    #[serde(default)]
    pub segment_samples: usize,
    #[serde(default)]
    pub nfft: usize,
    #[serde(default)]
    pub hop: usize,
    #[serde(default)]
    pub overlap: f32,
    pub files: Vec<ModelFile>,
    pub license: ModelLicense,
    #[serde(default)]
    pub origin: serde_json::Value,
    #[serde(default)]
    pub verification: serde_json::Value,
}

#[derive(Clone, Debug)]
pub struct ModelPackage {
    pub dir: PathBuf,
    pub manifest: ModelManifest,
}

/// The SHA-256 of a file, as lowercase hex. Also used by the app's updater
/// to check a downloaded package.
pub fn sha256_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

impl ModelPackage {
    /// Read a package's manifest and check its files are present with the
    /// declared sizes. Cheap; does not hash.
    pub fn open(dir: &Path) -> Result<Self> {
        let bytes = fs::read(dir.join("manifest.json"))
            .map_err(|e| Error::Invalid(format!("{}: no readable manifest.json ({e})", dir.display())))?;
        let manifest: ModelManifest = serde_json::from_slice(&bytes)?;
        if manifest.format != MODEL_FORMAT {
            return Err(Error::Invalid(format!("{} is not a model package", dir.display())));
        }
        if manifest.format_version > MODEL_FORMAT_VERSION {
            return Err(Error::Invalid(format!(
                "model package format v{} is newer than this build supports",
                manifest.format_version
            )));
        }
        // An id becomes a directory name; keep it boring.
        if manifest.id.is_empty() || !manifest.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
            return Err(Error::Invalid(format!("invalid model id {:?}", manifest.id)));
        }
        for f in &manifest.files {
            if f.name.contains(['/', '\\']) || f.name.starts_with('.') {
                return Err(Error::Invalid(format!("invalid file name {:?} in model manifest", f.name)));
            }
            let size = fs::metadata(dir.join(&f.name)).map(|m| m.len()).map_err(|_| {
                Error::Invalid(format!("model {}: file {} is missing", manifest.id, f.name))
            })?;
            if size != f.bytes {
                return Err(Error::Invalid(format!(
                    "model {}: {} is {size} bytes, manifest says {}",
                    manifest.id, f.name, f.bytes
                )));
            }
        }
        Ok(ModelPackage { dir: dir.to_path_buf(), manifest })
    }

    /// Hash every file against the manifest. Run on install and on demand.
    pub fn verify(&self) -> Result<()> {
        for f in &self.manifest.files {
            let actual = sha256_file(&self.dir.join(&f.name))?;
            if !actual.eq_ignore_ascii_case(&f.sha256) {
                return Err(Error::Invalid(format!(
                    "model {}: {} is corrupt or was modified (SHA-256 mismatch)",
                    self.manifest.id, f.name
                )));
            }
        }
        Ok(())
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    pub fn total_bytes(&self) -> u64 {
        self.manifest.files.iter().map(|f| f.bytes).sum()
    }
}

/// The directory installed models live in.
pub struct ModelStore {
    pub root: PathBuf,
}

impl ModelStore {
    /// `AMS_MODELS` if set; else a `models` folder shipped next to the
    /// program; else a per-user application data directory.
    pub fn default_location() -> Result<Self> {
        if ams_core::channel::offline_trial() {
            let root = ams_core::integrity::program_dir()
                .ok_or_else(|| Error::Invalid("missing application folder".into()))?;
            return Ok(ModelStore { root: root.join("models") });
        }
        if let Some(dir) = std::env::var_os("AMS_MODELS") {
            return Ok(ModelStore { root: PathBuf::from(dir) });
        }
        if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("models"))) {
            if dir.is_dir() {
                return Ok(ModelStore { root: dir });
            }
        }
        let base = if cfg!(windows) {
            std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        } else if cfg!(target_os = "macos") {
            std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
        } else {
            std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        };
        let base = base.ok_or_else(|| Error::Invalid("cannot determine a data directory; set AMS_MODELS".into()))?;
        Ok(ModelStore { root: base.join("Sonatina").join("models") })
    }

    pub fn list(&self) -> Vec<ModelPackage> {
        let mut found: Vec<ModelPackage> = fs::read_dir(&self.root)
            .map(|rd| rd.filter_map(|e| e.ok()).filter_map(|e| ModelPackage::open(&e.path()).ok()).collect())
            .unwrap_or_default();
        found.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        found
    }

    pub fn get(&self, id: &str) -> Result<ModelPackage> {
        if ams_core::channel::is_stable() && id.eq_ignore_ascii_case("htdemucs") {
            return Err(Error::Invalid("Use separate vocal and backing tracks in this edition".into()));
        }
        let dir = self.root.join(id);
        if !dir.join("manifest.json").exists() {
            return Err(Error::Invalid(format!(
                "model \"{id}\" is not installed (looked in {})",
                self.root.display()
            )));
        }
        ModelPackage::open(&dir)
    }

    /// Copy a package into the store after verifying its checksums. Only the
    /// manifest and the files it lists are copied.
    pub fn install_from_dir(&self, source: &Path) -> Result<ModelPackage> {
        let package = ModelPackage::open(source)?;
        package.verify()?;
        let dest = self.root.join(&package.manifest.id);
        let staging = self.root.join(format!(".installing-{}", package.manifest.id));
        let _ = fs::remove_dir_all(&staging);
        fs::create_dir_all(&staging)?;
        let copy = || -> Result<()> {
            for f in &package.manifest.files {
                fs::copy(source.join(&f.name), staging.join(&f.name))?;
            }
            fs::copy(source.join("manifest.json"), staging.join("manifest.json"))?;
            ModelPackage::open(&staging)?.verify()
        };
        if let Err(e) = copy() {
            let _ = fs::remove_dir_all(&staging);
            return Err(e);
        }
        if dest.exists() {
            fs::remove_dir_all(&dest)?;
        }
        fs::rename(&staging, &dest)?;
        ModelPackage::open(&dest)
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let package = self.get(id)?;
        fs::remove_dir_all(package.dir)?;
        Ok(())
    }
}
