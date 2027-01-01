//! Checking the program's own components before they are trusted.
//!
//! A package carries `components.json`: every file it installs, with its
//! size and SHA-256. The in-app update installs that list only when its
//! hash is the one in the signed version file, so after an update or a
//! repair the list on disk is the publisher's. Developer builds run from a
//! build folder without a list: then nothing is compared, and the checks
//! below only refuse what is never right (paths outside the folder, links).
//!
//! What is checked when, so that checking never becomes the slow part:
//!
//! - Showing whether something is there (the settings' lights, a setup
//!   message): existence and size only, [`check_sizes`].
//! - Before a library is loaded or a program is started: that one file in
//!   full, through a handle that stops it being changed, renamed or deleted
//!   until it is in use ([`verify_component`], [`Pinned`]). Once per process.
//! - Installing, updating, repairing, `ams doctor --full`: every file in
//!   full, [`check_full`].
//!
//! The list on disk is only as safe as the folder it is in: whoever can
//! write the program folder can also replace Sonatina.exe. These checks
//! catch damaged and mixed-up files and refuse code from places it should
//! never come from (the current folder, PATH, links); they do not stop the
//! computer's owner from changing their own copy, and are not meant to.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component as PathPart, Path, PathBuf};

/// The list's file name, at the top of the program folder.
pub const COMPONENTS: &str = "components.json";

/// One file of the package.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Component {
    /// Relative to the program folder, with `/`.
    pub path: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: String,
    /// exe, dll, model, data, licence or doc.
    #[serde(default)]
    pub kind: String,
}

/// `components.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Components {
    pub schema: u32,
    pub product: String,
    pub version: String,
    #[serde(default)]
    pub channel: String,
    #[serde(default)]
    pub build: String,
    pub files: Vec<Component>,
}

impl Components {
    /// Reads a list and refuses one that is not Sonatina's, names a path
    /// outside the folder, or names a file twice.
    pub fn parse(bytes: &[u8]) -> Result<Components, String> {
        let list: Components = serde_json::from_slice(bytes).map_err(|e| format!("components list unreadable: {e}"))?;
        if list.schema != 1 || list.product != "sonatina" {
            return Err("components list is not Sonatina's".into());
        }
        let mut seen = std::collections::BTreeSet::new();
        for file in &list.files {
            if safe_relative(&file.path).is_none() {
                return Err(format!("components list names an unsafe path: {:?}", file.path));
            }
            if file.sha256.len() != 64 || !file.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("components list has no valid SHA-256 for {}", file.path));
            }
            if !seen.insert(fold(&file.path)) {
                return Err(format!("components list names {} twice", file.path));
            }
        }
        Ok(list)
    }

    /// The list in `dir`: `None` when there is none (a developer build).
    pub fn load(dir: &Path) -> Option<Result<Components, String>> {
        match std::fs::read(dir.join(COMPONENTS)) {
            Ok(bytes) => Some(Components::parse(&bytes)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => Some(Err(format!("components list unreadable: {e}"))),
        }
    }

    /// The entry for `path` (either slash; letter case ignored, as Windows
    /// does).
    pub fn get(&self, path: &str) -> Option<&Component> {
        let wanted = fold(path);
        self.files.iter().find(|f| fold(&f.path) == wanted)
    }
}

/// A path as Windows compares it: `/`, lower case.
pub fn fold(path: &str) -> String {
    path.replace('\\', "/").to_lowercase()
}

/// Names Windows keeps for devices, with or without an extension.
const DEVICES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8", "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5",
    "lpt6", "lpt7", "lpt8", "lpt9",
];

/// A relative path from a list, a zip or a project file, as a path that
/// stays inside whatever folder it is joined to; `None` for anything that
/// could leave it or mean something else on Windows: an absolute path, a
/// drive (`C:x`), `..`, a stream (`:`), an empty or `.` part, a part ending
/// in a dot or space (Windows drops those), a device name (`NUL`), control
/// characters or wildcards. Both slashes separate.
pub fn safe_relative(path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.starts_with(['/', '\\']) {
        return None;
    }
    let mut out = PathBuf::new();
    for part in path.split(['/', '\\']) {
        if part.is_empty() || part == "." || part == ".." || part.ends_with(['.', ' ']) {
            return None;
        }
        if part.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c)) {
            return None;
        }
        let stem = part.split('.').next().unwrap_or(part).trim_end().to_ascii_lowercase();
        if DEVICES.contains(&stem.as_str()) {
            return None;
        }
        out.push(part);
    }
    // Belt and braces: what Rust makes of it must be plain names only.
    out.components().all(|c| matches!(c, PathPart::Normal(_))).then_some(out)
}

/// How a component stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Fine,
    Missing,
    /// There, but not the file the list names (size or SHA-256).
    Damaged,
}

/// One component and how it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub path: String,
    pub kind: String,
    pub check: Check,
}

/// Existence and size of every listed file: cheap enough for start-up.
pub fn check_sizes(dir: &Path, list: &Components) -> Vec<Finding> {
    list.files.iter().map(|f| Finding { path: f.path.clone(), kind: f.kind.clone(), check: size_check(dir, f) }).collect()
}

fn size_check(dir: &Path, file: &Component) -> Check {
    let Some(rel) = safe_relative(&file.path) else { return Check::Damaged };
    match std::fs::symlink_metadata(dir.join(rel)) {
        Ok(meta) if is_link(&meta) || !meta.is_file() => Check::Damaged,
        Ok(meta) if meta.len() != file.size => Check::Damaged,
        Ok(_) => Check::Fine,
        Err(_) => Check::Missing,
    }
}

/// Every listed file in full (size and SHA-256): for install, update,
/// repair and `ams doctor --full`.
pub fn check_full(dir: &Path, list: &Components) -> Vec<Finding> {
    list.files
        .iter()
        .map(|f| {
            let check = match size_check(dir, f) {
                Check::Fine => match pin(&dir.join(safe_relative(&f.path).expect("checked by size_check"))).and_then(|mut p| p.sha256()) {
                    Ok(hash) if hash.eq_ignore_ascii_case(&f.sha256) => Check::Fine,
                    Ok(_) => Check::Damaged,
                    Err(_) => Check::Missing,
                },
                other => other,
            };
            Finding { path: f.path.clone(), kind: f.kind.clone(), check }
        })
        .collect()
}

#[cfg(windows)]
fn is_link(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    meta.file_type().is_symlink() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn is_link(meta: &std::fs::Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// SHA-256 of everything `reader` gives, as lowercase hex.
pub fn sha256_hex(mut reader: impl Read) -> io::Result<String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

/// The SHA-256 of `bytes`.
pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A file held open so that no other program can change, rename or delete
/// it while it is checked and then used: it can still be read, loaded as a
/// library and started as a program. Dropping it lets go.
#[derive(Debug)]
pub struct Pinned {
    file: File,
    path: PathBuf,
}

/// Opens `path` for reading and pins it (see [`Pinned`]). A link is
/// refused: a component is a plain file.
pub fn pin(path: &Path) -> io::Result<Pinned> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_SHARE_READ: u32 = 0x1;
        // Without FILE_SHARE_WRITE and FILE_SHARE_DELETE nobody else can
        // write, rename or delete the file while this handle is open.
        options.share_mode(FILE_SHARE_READ);
    }
    let file = options.open(path)?;
    let meta = std::fs::symlink_metadata(path)?;
    if is_link(&meta) || !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is a link, not a file", path.display())));
    }
    Ok(Pinned { file, path: path.to_path_buf() })
}

impl Pinned {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> io::Result<u64> {
        Ok(self.file.metadata()?.len())
    }

    pub fn is_empty(&self) -> io::Result<bool> {
        Ok(self.len()? == 0)
    }

    /// The SHA-256 of the pinned contents (read from the start).
    pub fn sha256(&mut self) -> io::Result<String> {
        use std::io::Seek;
        self.file.rewind()?;
        sha256_hex(&mut self.file)
    }

    /// Size, then SHA-256, against what the list says.
    pub fn matches(&mut self, size: u64, sha256: &str) -> io::Result<bool> {
        if self.len()? != size {
            return Ok(false);
        }
        Ok(self.sha256()?.eq_ignore_ascii_case(sha256))
    }

    /// The open file, for reading what was checked (never reopen by name).
    pub fn file(&mut self) -> &mut File {
        &mut self.file
    }
}

/// Why a component cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Damage {
    /// The file is not there.
    Missing(String),
    /// It is there but differs from the list.
    Changed(String),
    /// The program folder's list cannot be read.
    List(String),
}

/// Marks errors that mean "a component is damaged": the app recognises it
/// in an error from a lower layer and offers the repair.
pub const DAMAGED: &str = "component damaged:";

impl std::fmt::Display for Damage {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Damage::Missing(path) => write!(f, "{DAMAGED} {path} is missing"),
            Damage::Changed(path) => write!(f, "{DAMAGED} {path} does not match the program's components list"),
            Damage::List(e) => write!(f, "{DAMAGED} {e}"),
        }
    }
}

/// Before loading a library or starting a program of the package: pins
/// `file` and checks it in full against the program folder's list. Returns
/// the pinned file (hold it until the library is loaded or the program has
/// started), or `None` when there is nothing to compare: no list (a
/// developer build) or a file outside the program folder or not listed.
pub fn verify_component(file: &Path) -> Result<Option<Pinned>, Damage> {
    let Some(dir) = program_dir() else { return Ok(None) };
    verify_component_in(&dir, file)
}

/// [`verify_component`] for the program folder `dir`.
pub fn verify_component_in(dir: &Path, file: &Path) -> Result<Option<Pinned>, Damage> {
    let list = match Components::load(dir) {
        None => return Ok(None),
        Some(Ok(list)) => list,
        Some(Err(e)) => return Err(Damage::List(e)),
    };
    let Ok(rel) = file.strip_prefix(dir) else { return Ok(None) };
    let rel = rel.to_string_lossy().replace('\\', "/");
    let Some(entry) = list.get(&rel) else { return Ok(None) };
    let mut pinned = pin(file).map_err(|_| Damage::Missing(rel.clone()))?;
    match pinned.matches(entry.size, &entry.sha256) {
        Ok(true) => Ok(Some(pinned)),
        _ => Err(Damage::Changed(rel)),
    }
}

/// The folder the running program is in.
pub fn program_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Libraries lying at the top of the program folder. Windows loads a
/// library from there before its own System32 copy, so none belongs there
/// (the package keeps its libraries in subfolders).
pub fn stray_libraries(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dll")))
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// Why a program may not be started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchProblem {
    /// Not a full path: Windows would search for it.
    NotAbsolute,
    /// Not under one of the allowed folders (after following links).
    Elsewhere,
    Missing,
    /// A link or another reparse point instead of a plain file.
    Link,
}

impl std::fmt::Display for LaunchProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(match self {
            LaunchProblem::NotAbsolute => "not a full path",
            LaunchProblem::Elsewhere => "outside the allowed folders",
            LaunchProblem::Missing => "missing",
            LaunchProblem::Link => "a link, not a file",
        })
    }
}

/// Before starting a helper program that is not part of the package (the
/// songwriting worker's Python): it must be given by its full path, lie
/// inside one of `roots` once links are followed, and be a plain file. It
/// comes back pinned: hold it until the process has started.
pub fn check_launch(program: &Path, roots: &[PathBuf]) -> Result<Pinned, LaunchProblem> {
    if !program.is_absolute() {
        return Err(LaunchProblem::NotAbsolute);
    }
    let meta = std::fs::symlink_metadata(program).map_err(|_| LaunchProblem::Missing)?;
    if is_link(&meta) {
        return Err(LaunchProblem::Link);
    }
    if !meta.is_file() {
        return Err(LaunchProblem::Missing);
    }
    let real = std::fs::canonicalize(program).map_err(|_| LaunchProblem::Missing)?;
    let inside = roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).any(|root| real.starts_with(&root));
    if !inside {
        return Err(LaunchProblem::Elsewhere);
    }
    pin(program).map_err(|_| LaunchProblem::Missing)
}

/// Python code for `python -I -c <this> <script> <sha256> [arguments…]`:
/// reads the worker script once, checks its SHA-256 and runs the bytes it
/// checked, so the file cannot be swapped between the check and the run.
/// Exit status 97 means the script did not match.
pub const PYTHON_BOOTSTRAP: &str = "import hashlib,sys\n\
p,h=sys.argv[1],sys.argv[2]\n\
b=open(p,'rb').read()\n\
if hashlib.sha256(b).hexdigest()!=h.lower():\n sys.stderr.write('Sonatina: the worker script does not match this program\\n');sys.exit(97)\n\
sys.argv=[p]+sys.argv[3:]\n\
g={'__name__':'__main__','__file__':p,'__builtins__':__builtins__}\n\
exec(compile(b,p,'exec'),g)\n";

/// The exit status [`PYTHON_BOOTSTRAP`] uses for a script that does not
/// match.
pub const PYTHON_BOOTSTRAP_MISMATCH: i32 = 97;

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    #[link(name = "kernel32", kind = "raw-dylib")]
    extern "system" {
        fn SetDllDirectoryW(path: *const u16) -> i32;
        fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
        fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
        fn GetSystemWindowsDirectoryW(buf: *mut u16, size: u32) -> u32;
        fn GetDiskFreeSpaceExW(dir: *const u16, free: *mut u64, total: *mut u64, total_free: *mut u64) -> i32;
        fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32;
        fn GetLastError() -> u32;
    }

    const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: u32 = 0x100;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x800;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    pub fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub fn remove_current_dir_from_search() -> bool {
        let empty = [0u16];
        // SAFETY: a NUL-terminated (empty) string.
        unsafe { SetDllDirectoryW(empty.as_ptr()) != 0 }
    }

    pub fn load_library(path: &Path) -> Result<isize, u32> {
        let name = wide(path);
        // SAFETY: NUL-terminated path; the module stays loaded for the
        // life of the process (it is never freed).
        let module = unsafe { LoadLibraryExW(name.as_ptr(), 0, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module == 0 {
            // SAFETY: no arguments.
            Err(unsafe { GetLastError() })
        } else {
            Ok(module)
        }
    }

    fn folder(get: unsafe extern "system" fn(*mut u16, u32) -> u32) -> Option<PathBuf> {
        let mut buf = vec![0u16; 520];
        // SAFETY: the buffer is as long as the size passed.
        let n = unsafe { get(buf.as_mut_ptr(), buf.len() as u32) } as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..n])))
    }

    pub fn system_dir() -> Option<PathBuf> {
        folder(GetSystemDirectoryW)
    }

    pub fn windows_dir() -> Option<PathBuf> {
        folder(GetSystemWindowsDirectoryW)
    }

    pub fn free_space(dir: &Path) -> Option<u64> {
        let name = wide(dir);
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        // SAFETY: NUL-terminated path and three output integers.
        let ok = unsafe { GetDiskFreeSpaceExW(name.as_ptr(), &mut free, &mut total, &mut total_free) };
        (ok != 0).then_some(free)
    }

    pub fn replace_file(from: &Path, to: &Path) -> std::io::Result<()> {
        let (a, b) = (wide(from), wide(to));
        // SAFETY: two NUL-terminated paths.
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }
}

/// Takes the current folder out of the places Windows looks in for
/// libraries, for the whole process. Called first thing in `main`: a
/// library someone left in the folder a song was opened from must never
/// load. (PATH still counts for libraries that Windows' own folder does not
/// have; the inference runtime is loaded with [`load_library`], which
/// ignores PATH too.)
pub fn harden_library_search() -> bool {
    #[cfg(windows)]
    {
        win::remove_current_dir_from_search()
    }
    #[cfg(not(windows))]
    {
        true
    }
}

/// Loads a library by its full path so that the libraries it needs come
/// only from its own folder or Windows' System32, never from the current
/// folder or PATH. It stays loaded; loading the same path again (as the
/// ONNX Runtime binding does) finds this copy. Returns the Windows error
/// number on failure (126: a library it needs is missing).
#[cfg(windows)]
pub fn load_library(path: &Path) -> Result<isize, u32> {
    win::load_library(path)
}

/// Windows' System32 folder, as Windows reports it (not from the
/// environment, which anyone starting the program can change).
pub fn system_dir() -> PathBuf {
    #[cfg(windows)]
    if let Some(dir) = win::system_dir() {
        return dir;
    }
    PathBuf::from(r"C:\Windows\System32")
}

/// A program that comes with Windows, by its full path in System32.
pub fn system_program(name: &str) -> Option<PathBuf> {
    let path = system_dir().join(name);
    path.is_file().then_some(path)
}

/// A program in the Windows folder itself (explorer.exe).
pub fn windows_program(name: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let dir = win::windows_dir().unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    #[cfg(not(windows))]
    let dir = PathBuf::from("/usr/bin");
    let path = dir.join(name);
    path.is_file().then_some(path)
}

/// Bytes free for this user on the drive holding `dir`.
pub fn free_space(dir: &Path) -> Option<u64> {
    #[cfg(windows)]
    {
        win::free_space(dir)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        None
    }
}

/// Moves `from` over `to` in one step, written through to the disk: a
/// reader sees the old file or the new one, never half of either.
pub fn replace_file(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        win::replace_file(from, to)
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to)
    }
}

/// How long a file that is in use is waited for.
const PATIENCE: std::time::Duration = std::time::Duration::from_millis(300);

/// Whether something failed because another program holds the file. Windows
/// says "access denied" when a file held open is to be replaced or deleted.
pub fn in_use(error: &io::Error) -> bool {
    cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Does `what` to a file, again and again for a moment while the file is in
/// use: virus scanners, search indexes and sync programs open what was just
/// written, and let go of it at once. What fails for longer, or for another
/// reason, is returned.
pub fn patiently<T>(mut what: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let start = std::time::Instant::now();
    loop {
        match what() {
            Err(e) if in_use(&e) && start.elapsed() < PATIENCE => std::thread::sleep(std::time::Duration::from_millis(15)),
            done => return done,
        }
    }
}

/// Writes `bytes` as `path` so that a cut-off write (a full disk, a power
/// cut, the program ending) leaves the earlier file whole: they go to a
/// file beside it, are flushed to the disk, and that file takes its place.
pub fn write_whole(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".new");
    let draft = path.with_file_name(name);
    let written = (|| {
        let mut file = File::create(&draft)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        patiently(|| replace_file(&draft, path))
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&draft);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_whole_file_takes_the_place_of_the_old_one() {
        let dir = temp();
        let path = dir.path().join("settings.json");
        write_whole(&path, b"one").unwrap();
        write_whole(&path, b"two, longer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"two, longer");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no draft is left behind");
        // Nowhere to write: an error, and nothing appears.
        assert!(write_whole(&dir.path().join("missing").join("x.json"), b"x").is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_file_in_use_is_waited_for_but_not_for_ever() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp();
        let path = dir.path().join("note-edits.json");
        write_whole(&path, b"old").unwrap();
        let held = || std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        let hold = held();
        let waiting = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            drop(hold);
        });
        write_whole(&path, b"new").unwrap();
        waiting.join().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let hold = held();
        let start = std::time::Instant::now();
        assert!(in_use(&patiently(|| std::fs::read(&path)).unwrap_err()));
        assert!(write_whole(&path, b"newer").is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(3));
        drop(hold);
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "no draft is left behind");
        // Not there is not in use: said at once.
        let start = std::time::Instant::now();
        assert!(patiently(|| std::fs::read(dir.path().join("none"))).is_err());
        assert!(start.elapsed() < std::time::Duration::from_millis(50));
    }

    fn temp() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn only_plain_relative_paths_are_safe() {
        for good in ["Sonatina.exe", "onnxruntime/onnxruntime.dll", r"models\htdemucs\model.onnx", "使用说明.txt", "licenses/a.b.txt"] {
            assert!(safe_relative(good).is_some(), "{good}");
        }
        for bad in [
            "", "/etc/passwd", r"\Windows\x.dll", "..", "../x", r"..\x", "a/../../x", "a//b", "./x", "C:x", r"C:\x", "x:stream", "a/b:c", "NUL", "nul.txt",
            "a/CON", "com1.dll", "x.", "x ", "a/./b", "a\u{0}b", "a*b", "a?b", "\\\\server\\share\\x",
        ] {
            assert!(safe_relative(bad).is_none(), "{bad:?}");
        }
    }

    fn list(files: &[(&str, &[u8])]) -> Components {
        Components {
            schema: 1,
            product: "sonatina".into(),
            version: "0.1.3".into(),
            channel: "test".into(),
            build: String::new(),
            files: files.iter().map(|(p, b)| Component { path: p.to_string(), size: b.len() as u64, sha256: sha256_hex(*b).unwrap(), kind: "data".into() }).collect(),
        }
    }

    #[test]
    fn a_list_must_be_sonatinas_with_safe_unique_paths() {
        let good = list(&[("a.txt", b"a"), ("dir/b.txt", b"b")]);
        let bytes = serde_json::to_vec(&good).unwrap();
        assert_eq!(Components::parse(&bytes).unwrap(), good);
        assert!(good.get("DIR\\B.TXT").is_some(), "either slash, any case");
        let mut other = good.clone();
        other.product = "larimar".into();
        assert!(Components::parse(&serde_json::to_vec(&other).unwrap()).is_err());
        let mut escape = good.clone();
        escape.files[0].path = "../x.dll".into();
        assert!(Components::parse(&serde_json::to_vec(&escape).unwrap()).is_err());
        let mut twice = good.clone();
        twice.files[1].path = "A.TXT".into();
        assert!(Components::parse(&serde_json::to_vec(&twice).unwrap()).is_err());
        let mut no_hash = good;
        no_hash.files[0].sha256 = "abc".into();
        assert!(Components::parse(&serde_json::to_vec(&no_hash).unwrap()).is_err());
    }

    #[test]
    fn missing_and_damaged_files_are_told_apart() {
        let dir = temp();
        let list = list(&[("a.txt", b"hello"), ("sub/b.bin", b"0123456789"), ("gone.dll", b"x")]);
        std::fs::write(dir.path().join("a.txt"), b"hello").unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        // Same size, one byte changed: only the full check sees it.
        std::fs::write(dir.path().join("sub/b.bin"), b"0123456780").unwrap();
        let cheap: Vec<Check> = check_sizes(dir.path(), &list).into_iter().map(|f| f.check).collect();
        assert_eq!(cheap, [Check::Fine, Check::Fine, Check::Missing]);
        let full: Vec<Check> = check_full(dir.path(), &list).into_iter().map(|f| f.check).collect();
        assert_eq!(full, [Check::Fine, Check::Damaged, Check::Missing]);
        std::fs::write(dir.path().join("a.txt"), b"hello!").unwrap();
        assert_eq!(check_sizes(dir.path(), &list)[0].check, Check::Damaged, "a different size is damage");
    }

    #[test]
    fn a_pinned_file_cannot_be_swapped_until_it_is_let_go() {
        let dir = temp();
        let path = dir.path().join("onnxruntime.dll");
        std::fs::write(&path, b"the checked library").unwrap();
        let mut pinned = pin(&path).unwrap();
        let hash = pinned.sha256().unwrap();
        assert!(pinned.matches(19, &hash).unwrap());
        #[cfg(windows)]
        {
            // What an attacker would do between the check and the load.
            assert!(std::fs::write(&path, b"another library!!!!").is_err(), "writing must be refused");
            assert!(std::fs::rename(&path, dir.path().join("moved.dll")).is_err(), "renaming must be refused");
            assert!(std::fs::remove_file(&path).is_err(), "deleting must be refused");
            assert!(std::fs::File::open(&path).is_ok(), "reading is still allowed");
        }
        assert_eq!(pinned.sha256().unwrap(), hash, "what is used is what was checked");
        drop(pinned);
        std::fs::write(&path, b"replaced after use").unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_pinned_program_can_still_be_started() {
        let dir = temp();
        let exe = dir.path().join("where.exe");
        std::fs::copy(system_dir().join("where.exe"), &exe).unwrap();
        let pinned = pin(&exe).unwrap();
        let out = std::process::Command::new(&exe).arg("/?").output().unwrap();
        assert!(out.status.success());
        drop(pinned);
    }

    #[test]
    fn a_component_is_checked_in_full_before_use_and_unlisted_files_are_left_alone() {
        let dir = temp();
        let lib = dir.path().join("onnxruntime").join("onnxruntime.dll");
        std::fs::create_dir_all(lib.parent().unwrap()).unwrap();
        std::fs::write(&lib, b"runtime bytes").unwrap();
        // No list: a developer build, nothing to compare.
        assert!(verify_component_in(dir.path(), &lib).unwrap().is_none());
        let good = list(&[("onnxruntime/onnxruntime.dll", b"runtime bytes")]);
        std::fs::write(dir.path().join(COMPONENTS), serde_json::to_vec(&good).unwrap()).unwrap();
        assert!(verify_component_in(dir.path(), &lib).unwrap().is_some());
        std::fs::write(&lib, b"runtime bytez").unwrap();
        assert_eq!(verify_component_in(dir.path(), &lib).unwrap_err(), Damage::Changed("onnxruntime/onnxruntime.dll".into()));
        std::fs::remove_file(&lib).unwrap();
        assert_eq!(verify_component_in(dir.path(), &lib).unwrap_err(), Damage::Missing("onnxruntime/onnxruntime.dll".into()));
        let other = dir.path().join("mine.dll");
        std::fs::write(&other, b"x").unwrap();
        assert!(verify_component_in(dir.path(), &other).unwrap().is_none(), "not on the list: not ours to judge");
        std::fs::write(dir.path().join(COMPONENTS), b"{not json").unwrap();
        assert!(matches!(verify_component_in(dir.path(), &other), Err(Damage::List(_))));
        assert!(Damage::Missing("x".into()).to_string().starts_with(DAMAGED));
    }

    #[test]
    fn helpers_start_only_from_their_own_folders() {
        let dir = temp();
        let runtime = dir.path().join("acestep-runtime");
        std::fs::create_dir_all(runtime.join("Scripts")).unwrap();
        let python = runtime.join("Scripts").join("python.exe");
        std::fs::write(&python, b"x").unwrap();
        let elsewhere = dir.path().join("elsewhere.exe");
        std::fs::write(&elsewhere, b"x").unwrap();
        let roots = [runtime.clone()];
        assert!(check_launch(&python, &roots).is_ok());
        assert_eq!(check_launch(Path::new("python.exe"), &roots).unwrap_err(), LaunchProblem::NotAbsolute);
        assert_eq!(check_launch(&elsewhere, &roots).unwrap_err(), LaunchProblem::Elsewhere);
        assert_eq!(check_launch(&runtime.join("nope.exe"), &roots).unwrap_err(), LaunchProblem::Missing);
        // A way out through "..": still outside once resolved.
        assert_eq!(check_launch(&runtime.join("..").join("elsewhere.exe"), &roots).unwrap_err(), LaunchProblem::Elsewhere);
    }

    #[test]
    fn stray_libraries_at_the_top_are_found() {
        let dir = temp();
        std::fs::write(dir.path().join("version.dll"), b"x").unwrap();
        std::fs::write(dir.path().join("Sonatina.exe"), b"x").unwrap();
        std::fs::create_dir(dir.path().join("onnxruntime")).unwrap();
        std::fs::write(dir.path().join("onnxruntime").join("onnxruntime.dll"), b"x").unwrap();
        assert_eq!(stray_libraries(dir.path()), [dir.path().join("version.dll")]);
    }

    #[cfg(windows)]
    #[test]
    fn system_folders_come_from_windows_not_the_environment() {
        let system = system_dir();
        assert!(system.join("kernel32.dll").is_file(), "{}", system.display());
        assert!(system_program("curl.exe").is_some());
        assert!(windows_program("explorer.exe").is_some());
        assert!(free_space(&std::env::temp_dir()).unwrap_or(0) > 0);
    }

    #[test]
    fn a_replaced_file_is_whole() {
        let dir = temp();
        let (tmp, dest) = (dir.path().join("x.tmp"), dir.path().join("x"));
        std::fs::write(&dest, b"old").unwrap();
        std::fs::write(&tmp, b"new").unwrap();
        replace_file(&tmp, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new");
        assert!(!tmp.exists());
    }
}
