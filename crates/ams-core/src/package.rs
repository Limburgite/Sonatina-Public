//! Unpacking and repairing from Sonatina's own zip package, by its
//! components list.
//!
//! The zip holds one folder, `Sonatina\`, with `components.json` at its top
//! (the files at the top of the zip are accepted too). Only files on that
//! list are written, each checked against its size and SHA-256 while it is
//! written; anything else in the zip stops the whole operation: an extra
//! program or library would otherwise be loaded at the next start.

use crate::integrity::{self, safe_relative, Check, Components, COMPONENTS};
use crate::zip::{Archive, ZipError};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

/// Why a package cannot be used. The app turns each into one sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackageError {
    Zip(ZipError),
    /// The package has no components list.
    NoList,
    /// The list cannot be read or is not Sonatina's.
    List(String),
    /// The list is not the one the signed version file vouches for.
    ListNotSigned,
    /// The package is another version than expected.
    Version { found: String, wanted: String },
    /// A file the list does not name; `program` when it would run as code.
    Unlisted { name: String, program: bool },
    /// A listed file the package does not have.
    Missing(String),
    /// A file differs from the list (size or SHA-256).
    Changed(String),
    /// Not enough room on the drive.
    Space { needed: u64, free: u64 },
    /// Nothing proves that the package belongs to this program.
    Untrusted,
    Io(String),
}

impl From<ZipError> for PackageError {
    fn from(e: ZipError) -> Self {
        PackageError::Zip(e)
    }
}

impl std::fmt::Display for PackageError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            PackageError::Zip(e) => write!(f, "{e}"),
            PackageError::NoList => write!(f, "the package has no components list"),
            PackageError::List(e) => write!(f, "{e}"),
            PackageError::ListNotSigned => write!(f, "the package's components list is not the one the signed version file names"),
            PackageError::Version { found, wanted } => write!(f, "the package is version {found}, expected {wanted}"),
            PackageError::Unlisted { name, program: true } => write!(f, "the package holds a program or library that is not on its list: {name}"),
            PackageError::Unlisted { name, program: false } => write!(f, "the package holds a file that is not on its list: {name}"),
            PackageError::Missing(name) => write!(f, "the package lacks {name}"),
            PackageError::Changed(name) => write!(f, "{name} does not match the components list"),
            PackageError::Space { needed, free } => write!(f, "not enough disk space: {} MB needed, {} MB free", needed / 1_048_576, free / 1_048_576),
            PackageError::Untrusted => write!(f, "nothing shows that this package belongs to this program"),
            PackageError::Io(e) => write!(f, "{e}"),
        }
    }
}

/// File types Windows runs or loads as code.
pub fn is_program(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".exe", ".dll", ".pyd", ".sys", ".com", ".scr", ".cpl", ".ocx", ".bat", ".cmd", ".ps1", ".psm1", ".vbs", ".js", ".jse", ".wsf", ".msi", ".lnk", ".py", ".pth"]
        .iter()
        .any(|x| lower.ends_with(x))
}

/// An opened package: its directory checked, its list read.
pub struct Package<R> {
    archive: Archive<R>,
    /// `Sonatina/` or nothing.
    prefix: String,
    pub list: Components,
    /// The list's own bytes, as in the zip.
    pub list_bytes: Vec<u8>,
}

/// Largest components list read (a real one is a few kilobytes).
const LIST_LIMIT: u64 = 4 << 20;

impl<R: Read + Seek> Package<R> {
    /// Opens a package and reads its list. `signed_list`, when given, is
    /// the SHA-256 of the list that the signed version file names: any
    /// other list is refused before a single file is looked at.
    pub fn open(reader: R, signed_list: Option<&str>) -> Result<Package<R>, PackageError> {
        let mut archive = Archive::open(reader)?;
        let prefix = if archive.find(&format!("Sonatina/{COMPONENTS}")).is_some() {
            "Sonatina/".to_string()
        } else if archive.find(COMPONENTS).is_some() {
            String::new()
        } else {
            return Err(PackageError::NoList);
        };
        let entry = archive.find(&format!("{prefix}{COMPONENTS}")).expect("found above").clone();
        let list_bytes = archive.read(&entry, LIST_LIMIT)?;
        if let Some(wanted) = signed_list {
            if !crate::zip::sha256_bytes(&list_bytes).eq_ignore_ascii_case(wanted) {
                return Err(PackageError::ListNotSigned);
            }
        }
        let list = Components::parse(&list_bytes).map_err(PackageError::List)?;
        Ok(Package { archive, prefix, list, list_bytes })
    }

    /// The package's path for a file of the program folder.
    fn entry(&self, rel: &str) -> Option<crate::zip::Entry> {
        self.archive.find(&format!("{}{rel}", self.prefix)).cloned()
    }

    /// Every entry must be the list itself, a folder, or a listed file; and
    /// every listed file must be there.
    pub fn check_contents(&self) -> Result<(), PackageError> {
        for entry in &self.archive.entries {
            let Some(rel) = entry.name.strip_prefix(self.prefix.as_str()).filter(|r| !r.is_empty()) else {
                if entry.dir && format!("{}/", entry.name) == self.prefix {
                    continue;
                }
                return Err(PackageError::Unlisted { program: is_program(&entry.name), name: entry.name.clone() });
            };
            if entry.dir || integrity::fold(rel) == COMPONENTS {
                continue;
            }
            match self.list.get(rel) {
                Some(file) if file.size == entry.size => {}
                Some(_) => return Err(PackageError::Changed(rel.to_string())),
                None => return Err(PackageError::Unlisted { program: is_program(rel), name: rel.to_string() }),
            }
        }
        for file in &self.list.files {
            if self.entry(&file.path).is_none_or(|e| e.dir) {
                return Err(PackageError::Missing(file.path.clone()));
            }
        }
        Ok(())
    }

    /// Writes one listed file to `dest`, checking it against the list as it
    /// is written. A file that does not match is removed again.
    pub fn extract_file(&mut self, rel: &str, dest: &Path) -> Result<(), PackageError> {
        let file = self.list.get(rel).cloned().ok_or_else(|| PackageError::Unlisted { name: rel.to_string(), program: is_program(rel) })?;
        let entry = self.entry(&file.path).ok_or_else(|| PackageError::Missing(file.path.clone()))?;
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).map_err(|e| PackageError::Io(e.to_string()))?;
        }
        let written = (|| {
            let mut out = File::create(dest).map_err(|e| PackageError::Io(e.to_string()))?;
            let hash = self.archive.copy(&entry, &mut out, file.size)?;
            out.sync_all().map_err(|e| PackageError::Io(e.to_string()))?;
            if hash.eq_ignore_ascii_case(&file.sha256) {
                Ok(())
            } else {
                Err(PackageError::Changed(file.path.clone()))
            }
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(dest);
        }
        written
    }

    /// Bytes the listed files take.
    pub fn total_size(&self) -> u64 {
        self.list.files.iter().map(|f| f.size).sum::<u64>() + self.list_bytes.len() as u64
    }

    /// Unpacks the whole package into `into` (which should be empty): the
    /// list and every listed file, after [`check_contents`] passed.
    pub fn extract_all(&mut self, into: &Path) -> Result<(), PackageError> {
        self.check_contents()?;
        std::fs::create_dir_all(into).map_err(|e| PackageError::Io(e.to_string()))?;
        if let Some(free) = integrity::free_space(into) {
            let needed = self.total_size();
            if free < needed {
                return Err(PackageError::Space { needed, free });
            }
        }
        let files: Vec<String> = self.list.files.iter().map(|f| f.path.clone()).collect();
        for rel in files {
            let path = into.join(safe_relative(&rel).expect("checked when the list was read"));
            self.extract_file(&rel, &path)?;
        }
        std::fs::write(into.join(COMPONENTS), &self.list_bytes).map_err(|e| PackageError::Io(e.to_string()))
    }
}

/// What a repair found and did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Repair {
    /// Files put back (relative paths).
    pub restored: Vec<String>,
    /// Files that were already right.
    pub fine: usize,
    /// Programs and libraries in the component folders that are on no list:
    /// reported, never deleted.
    pub strays: Vec<String>,
    /// Only looked: nothing was written.
    pub dry_run: bool,
}

fn old_copy(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// Puts back the files of the program folder `program` that are missing
/// or damaged, from the package `zip` the user chose (the download of this
/// very version). Only listed files are touched; songs, settings, the
/// monthly count and anything the user added are not. All or nothing: a
/// replaced file is kept as .old until every file is in, and put back if
/// one fails.
///
/// The package is trusted when its list agrees with the program folder's
/// own list file for file; without a list in the folder, when its
/// Sonatina.exe is the one in the folder.
pub fn repair(program: &Path, zip: &Path, version: &str, dry_run: bool) -> Result<Repair, PackageError> {
    let mut pinned = integrity::pin(zip).map_err(|e| PackageError::Io(e.to_string()))?;
    let reader = pinned.file().try_clone().map_err(|e| PackageError::Io(e.to_string()))?;
    let mut package = Package::open(reader, None)?;
    if package.list.version != version {
        return Err(PackageError::Version { found: package.list.version.clone(), wanted: version.to_string() });
    }
    package.check_contents()?;
    match Components::load(program) {
        Some(Ok(installed)) => {
            for file in &package.list.files {
                if installed.get(&file.path).is_some_and(|mine| !mine.sha256.eq_ignore_ascii_case(&file.sha256) || mine.size != file.size) {
                    return Err(PackageError::Untrusted);
                }
            }
            if installed.files.iter().any(|mine| package.list.get(&mine.path).is_none()) || installed.version != version {
                return Err(PackageError::Untrusted);
            }
        }
        _ => {
            // No list (or an unreadable one) here: the package must hold
            // exactly the program that is running from this folder.
            let exe = package.list.get("Sonatina.exe").ok_or(PackageError::Untrusted)?;
            let mut mine = integrity::pin(&program.join("Sonatina.exe")).map_err(|_| PackageError::Untrusted)?;
            if !mine.matches(exe.size, &exe.sha256).unwrap_or(false) {
                return Err(PackageError::Untrusted);
            }
        }
    }

    let findings = integrity::check_full(program, &package.list);
    let broken: Vec<String> = findings.iter().filter(|f| f.check != Check::Fine).map(|f| f.path.clone()).collect();
    let list_on_disk = std::fs::read(program.join(COMPONENTS)).ok();
    let list_needed = list_on_disk.as_deref() != Some(&package.list_bytes[..]);
    let mut report = Repair { restored: broken.clone(), fine: findings.len() - broken.len(), strays: strays(program, &package.list), dry_run };
    if list_needed {
        report.restored.push(COMPONENTS.to_string());
    }
    if dry_run || report.restored.is_empty() {
        return Ok(report);
    }
    let needed: u64 = broken.iter().filter_map(|p| package.list.get(p)).map(|f| f.size).sum();
    if let Some(free) = integrity::free_space(program) {
        if free < needed {
            return Err(PackageError::Space { needed, free });
        }
    }

    // Unpack next to each file first, then swap them all in.
    let mut fresh: Vec<(PathBuf, PathBuf)> = Vec::new();
    let undo_fresh = |fresh: &[(PathBuf, PathBuf)]| {
        for (tmp, _) in fresh {
            let _ = std::fs::remove_file(tmp);
        }
    };
    for rel in &broken {
        let target = program.join(safe_relative(rel).expect("checked when the list was read"));
        let mut tmp = target.as_os_str().to_owned();
        tmp.push(".repair");
        let tmp = PathBuf::from(tmp);
        if let Err(e) = package.extract_file(rel, &tmp) {
            undo_fresh(&fresh);
            return Err(e);
        }
        fresh.push((tmp, target));
    }
    if list_needed {
        let tmp = program.join(format!("{COMPONENTS}.repair"));
        if let Err(e) = std::fs::write(&tmp, &package.list_bytes) {
            undo_fresh(&fresh);
            return Err(PackageError::Io(e.to_string()));
        }
        fresh.push((tmp, program.join(COMPONENTS)));
    }
    let mut placed: Vec<(PathBuf, bool)> = Vec::new();
    let mut failure = None;
    for (tmp, target) in &fresh {
        let had_old = target.exists();
        if had_old {
            let old = old_copy(target);
            let _ = std::fs::remove_file(&old);
            if let Err(e) = std::fs::rename(target, &old) {
                failure = Some(PackageError::Io(format!("{}: {e}", target.display())));
                break;
            }
        }
        placed.push((target.clone(), had_old));
        if let Err(e) = std::fs::rename(tmp, target) {
            failure = Some(PackageError::Io(format!("{}: {e}", target.display())));
            break;
        }
    }
    match failure {
        None => {
            for (target, had_old) in &placed {
                if *had_old {
                    // A running program cannot be deleted: its .old goes at
                    // the next start (`remove_old_copies`).
                    let _ = std::fs::remove_file(old_copy(target));
                }
            }
            Ok(report)
        }
        Some(e) => {
            for (target, had_old) in placed.iter().rev() {
                let _ = std::fs::remove_file(target);
                if *had_old {
                    let _ = std::fs::rename(old_copy(target), target);
                }
            }
            undo_fresh(&fresh);
            Err(e)
        }
    }
}

/// Programs and libraries in the folders the package fills that are on no
/// list (the top of the program folder, and every folder a listed file is
/// in). Reported to the user, never deleted: they may be theirs.
pub fn strays(program: &Path, list: &Components) -> Vec<String> {
    let mut folders: Vec<PathBuf> = vec![PathBuf::new()];
    for file in &list.files {
        if let Some(parent) = safe_relative(&file.path).and_then(|p| p.parent().map(Path::to_path_buf)) {
            if !folders.contains(&parent) {
                folders.push(parent);
            }
        }
    }
    let mut found = Vec::new();
    for folder in folders {
        let Ok(read) = std::fs::read_dir(program.join(&folder)) else { continue };
        for entry in read.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if folder.as_os_str().is_empty() { name.clone() } else { format!("{}/{name}", folder.to_string_lossy().replace('\\', "/")) };
            if entry.path().is_file() && is_program(&name) && list.get(&rel).is_none() {
                found.push(rel);
            }
        }
    }
    found.sort();
    found
}

/// Removes the .old copies a repair or an update could not delete while
/// the program was running. Cheap: one look per listed file.
pub fn remove_old_copies(program: &Path) {
    let Some(Ok(list)) = Components::load(program) else { return };
    for file in &list.files {
        if let Some(rel) = safe_relative(&file.path) {
            let old = old_copy(&program.join(rel));
            if old.exists() {
                let _ = std::fs::remove_file(old);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrity::{sha256_hex, Component};
    use crate::zip::testing::{zip, Item};
    use std::io::Cursor;

    const FILES: [(&str, &[u8]); 4] = [
        ("Sonatina.exe", b"MZ the program"),
        ("onnxruntime/onnxruntime.dll", b"MZ the runtime"),
        ("models/htdemucs/model.onnx", b"the weights"),
        ("使用说明.txt", "说明".as_bytes()),
    ];

    fn list_of(files: &[(&str, &[u8])], version: &str) -> Components {
        Components {
            schema: 1,
            product: "sonatina".into(),
            version: version.into(),
            channel: "test".into(),
            build: "t".into(),
            files: files.iter().map(|(p, b)| Component { path: p.to_string(), size: b.len() as u64, sha256: sha256_hex(*b).unwrap(), kind: String::new() }).collect(),
        }
    }

    /// A package as the packaging script makes it, plus `extra` entries.
    fn package_bytes(version: &str, extra: &[Item]) -> (Vec<u8>, Vec<u8>) {
        let list = serde_json::to_vec(&list_of(&FILES, version)).unwrap();
        let names: Vec<String> = FILES.iter().map(|(p, _)| format!("Sonatina/{p}")).collect();
        let mut items: Vec<Item> = FILES.iter().zip(&names).map(|((_, b), n)| Item::file(n, b)).collect();
        items.push(Item::file("Sonatina/components.json", &list));
        for e in extra {
            items.push(Item { name: e.name, data: e.data, deflate: e.deflate, made_by: e.made_by, external: e.external });
        }
        (zip(&items), list)
    }

    #[test]
    fn a_complete_package_unpacks_and_only_the_signed_list_is_accepted() {
        let (bytes, list) = package_bytes("0.2.0", &[]);
        let dir = tempfile::tempdir().unwrap();
        let signed = crate::zip::sha256_bytes(&list);
        let mut package = Package::open(Cursor::new(bytes.clone()), Some(&signed)).unwrap();
        package.extract_all(&dir.path().join("new")).unwrap();
        assert_eq!(std::fs::read(dir.path().join("new/onnxruntime/onnxruntime.dll")).unwrap(), b"MZ the runtime");
        assert_eq!(std::fs::read(dir.path().join("new/components.json")).unwrap(), list);
        assert!(matches!(Package::open(Cursor::new(bytes), Some(&"0".repeat(64))), Err(PackageError::ListNotSigned)));
    }

    #[test]
    fn an_extra_program_or_file_and_a_missing_file_stop_the_whole_package() {
        for (extra, program) in [(Item::file("Sonatina/version.dll", b"MZ planted"), true), (Item::file("Sonatina/onnxruntime/extra.exe", b"MZ"), true), (Item::file("Sonatina/notes.txt", b"hi"), false), (Item::file("elsewhere.txt", b"hi"), false)] {
            let name = extra.name.trim_start_matches("Sonatina/").to_string();
            let (bytes, _) = package_bytes("0.2.0", &[extra]);
            let dir = tempfile::tempdir().unwrap();
            let mut package = Package::open(Cursor::new(bytes), None).unwrap();
            assert_eq!(package.extract_all(&dir.path().join("new")), Err(PackageError::Unlisted { name, program }));
            assert!(!dir.path().join("new").join("Sonatina.exe").exists(), "nothing is written");
        }
        // A listed file left out.
        let list = serde_json::to_vec(&list_of(&FILES, "0.2.0")).unwrap();
        let bytes = zip(&[Item::file("Sonatina/Sonatina.exe", FILES[0].1), Item::file("Sonatina/components.json", &list)]);
        let package = Package::open(Cursor::new(bytes), None).unwrap();
        assert!(matches!(package.check_contents(), Err(PackageError::Missing(_))));
        // A traversal entry never gets as far as the list.
        let (bytes, _) = package_bytes("0.2.0", &[Item::file("Sonatina/../evil.exe", b"MZ")]);
        assert!(matches!(Package::open(Cursor::new(bytes), None), Err(PackageError::Zip(ZipError::UnsafePath(_)))));
        // A link entry neither.
        let (bytes, _) = package_bytes("0.2.0", &[Item::link("Sonatina/link", br"C:\Windows")]);
        assert!(matches!(Package::open(Cursor::new(bytes), None), Err(PackageError::Zip(ZipError::Link(_)))));
    }

    #[test]
    fn a_file_that_differs_from_its_list_entry_is_refused_and_removed() {
        let list = list_of(&FILES, "0.2.0");
        let list_bytes = serde_json::to_vec(&list).unwrap();
        // Same size, other bytes.
        let bytes = zip(&[
            Item::file("Sonatina/Sonatina.exe", b"MZ the PROGRAM"),
            Item::file("Sonatina/onnxruntime/onnxruntime.dll", FILES[1].1),
            Item::file("Sonatina/models/htdemucs/model.onnx", FILES[2].1),
            Item::file("Sonatina/使用说明.txt", FILES[3].1),
            Item::file("Sonatina/components.json", &list_bytes),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut package = Package::open(Cursor::new(bytes), None).unwrap();
        assert_eq!(package.extract_all(&dir.path().join("new")), Err(PackageError::Changed("Sonatina.exe".into())));
        assert!(!dir.path().join("new/Sonatina.exe").exists());
    }

    fn install(dir: &Path, version: &str) {
        for (p, b) in FILES {
            let path = dir.join(safe_relative(p).unwrap());
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b).unwrap();
        }
        std::fs::write(dir.join(COMPONENTS), serde_json::to_vec(&list_of(&FILES, version)).unwrap()).unwrap();
    }

    #[test]
    fn a_repair_puts_back_only_damaged_and_missing_files_and_never_deletes_the_users() {
        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("Sonatina");
        install(&program, "0.2.0");
        let (bytes, _) = package_bytes("0.2.0", &[]);
        let zip_path = temp.path().join("Sonatina-0.2.0-windows-x64.zip");
        std::fs::write(&zip_path, &bytes).unwrap();
        std::fs::write(program.join("onnxruntime/onnxruntime.dll"), b"MZ the RUNTIME").unwrap();
        std::fs::remove_file(program.join("models/htdemucs/model.onnx")).unwrap();
        std::fs::write(program.join("onnxruntime/mine.dll"), b"the user's").unwrap();
        std::fs::create_dir_all(program.join("acestep-runtime")).unwrap();
        std::fs::write(program.join("acestep-runtime/python.exe"), b"the user's runtime").unwrap();

        let look = repair(&program, &zip_path, "0.2.0", true).unwrap();
        assert_eq!(look.restored, ["onnxruntime/onnxruntime.dll", "models/htdemucs/model.onnx"]);
        assert_eq!(look.strays, ["onnxruntime/mine.dll"]);
        assert_eq!(std::fs::read(program.join("onnxruntime/onnxruntime.dll")).unwrap(), b"MZ the RUNTIME", "a dry run writes nothing");

        let done = repair(&program, &zip_path, "0.2.0", false).unwrap();
        assert_eq!(done.restored.len(), 2);
        assert_eq!(done.fine, 2);
        assert_eq!(std::fs::read(program.join("onnxruntime/onnxruntime.dll")).unwrap(), FILES[1].1);
        assert_eq!(std::fs::read(program.join("models/htdemucs/model.onnx")).unwrap(), FILES[2].1);
        assert_eq!(std::fs::read(program.join("onnxruntime/mine.dll")).unwrap(), b"the user's");
        assert_eq!(std::fs::read(program.join("acestep-runtime/python.exe")).unwrap(), b"the user's runtime");
        assert!(!program.join("onnxruntime/onnxruntime.dll.old").exists() && !program.join("onnxruntime/onnxruntime.dll.repair").exists());
        assert!(repair(&program, &zip_path, "0.2.0", false).unwrap().restored.is_empty(), "nothing left to do");
    }

    #[test]
    fn a_repair_takes_only_a_package_of_this_very_version() {
        let temp = tempfile::tempdir().unwrap();
        let program = temp.path().join("Sonatina");
        install(&program, "0.2.0");
        let zip_path = temp.path().join("p.zip");
        std::fs::write(&zip_path, package_bytes("0.1.9", &[]).0).unwrap();
        assert!(matches!(repair(&program, &zip_path, "0.2.0", false), Err(PackageError::Version { .. })));
        // Same version number, other files: not this build.
        let mut files = FILES;
        files[1].1 = b"MZ other runtime";
        let list = serde_json::to_vec(&list_of(&files, "0.2.0")).unwrap();
        let names: Vec<String> = files.iter().map(|(p, _)| format!("Sonatina/{p}")).collect();
        let mut items: Vec<Item> = files.iter().zip(&names).map(|((_, b), n)| Item::file(n, b)).collect();
        items.push(Item::file("Sonatina/components.json", &list));
        std::fs::write(&zip_path, zip(&items)).unwrap();
        assert_eq!(repair(&program, &zip_path, "0.2.0", false), Err(PackageError::Untrusted));
        // Without a list in the folder: only with the very same program.
        std::fs::remove_file(program.join(COMPONENTS)).unwrap();
        std::fs::write(&zip_path, package_bytes("0.2.0", &[]).0).unwrap();
        let done = repair(&program, &zip_path, "0.2.0", false).unwrap();
        assert_eq!(done.restored, [COMPONENTS]);
        std::fs::remove_file(program.join(COMPONENTS)).unwrap();
        std::fs::write(program.join("Sonatina.exe"), b"MZ another exe").unwrap();
        assert_eq!(repair(&program, &zip_path, "0.2.0", false), Err(PackageError::Untrusted));
    }

    #[test]
    fn old_copies_left_by_a_running_program_go_at_the_next_start() {
        let temp = tempfile::tempdir().unwrap();
        install(temp.path(), "0.2.0");
        std::fs::write(temp.path().join("Sonatina.exe.old"), b"old").unwrap();
        std::fs::write(temp.path().join("notes.old"), b"the user's").unwrap();
        remove_old_copies(temp.path());
        assert!(!temp.path().join("Sonatina.exe.old").exists());
        assert!(temp.path().join("notes.old").exists());
    }
}
