//! Updates for the portable Windows version: checked only when the user asks,
//! installed from inside the program.
//!
//! 1. Check: one request for the signed version file on limburgite.com
//!    (`windows.signed.json`, see [`verify`]), through Windows' own curl.exe
//!    (the program has no HTTP library). Nothing is sent but the request
//!    itself. Only a file signed by a key this build carries ([`keys`]) can
//!    lead to an install. Without one (no keys yet, or no signed file on
//!    the website) the plain `windows.json` that every Limburgite app reads
//!    is shown: the new version and its release page, never an install.
//! 2. Download: the Windows zip from dl.limburgite.com into
//!    `<program>\update\`, after checking there is room. From then on the
//!    file is held so that nothing can change it, and checked against the
//!    signed size and SHA-256. A file that does not match is deleted.
//! 3. Unpack by Sonatina itself (`ams_core::package`) into
//!    `<program>\update\new\Sonatina\`: only the files on the package's
//!    components list, whose own SHA-256 the signed file names; any other
//!    file, a link or a name leading out of the folder stops it. The new
//!    Sonatina.exe must carry the signed version number.
//! 4. Restart: the new Sonatina.exe is started with `--apply-update <program
//!    folder>` and this one closes. The new one accepts that only when it
//!    runs from that folder's `update\new\`, checks every file of its own
//!    folder against its list once more, waits until the old .exe is free,
//!    and copies the listed files over the program folder (Sonatina.exe
//!    last; the replaced ones are kept as .old until every file is in, and
//!    put back if anything fails). A journal (`update\apply.json`) lets the
//!    next start finish or undo an update the computer was turned off in
//!    ([`recover`]). Then it starts the program from its usual place and
//!    exits; that start removes `update\`. Files the package does not have,
//!    such as a composer runtime or model the user put next to the program,
//!    are never touched, and songs live in another folder.
//!
//! An install from the Microsoft Store is updated by the Store: there the
//! program only checks.

mod keys;
mod verify;

use crate::lang::tr;
use ams_core::integrity::{self, Components, COMPONENTS};
use ams_core::package::{Package, PackageError};
use eframe::egui;
use std::cmp::Ordering;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The newest version, in the format all Limburgite apps read from the
/// website (`schema` 1): shown, never installed. `AMS_UPDATE_URL` replaces
/// it (developer builds only, for self-checks).
const MANIFEST: &str = "https://limburgite.com/updates/sonatina/windows.json";
/// The signed version file of the official download, and of test builds.
/// `AMS_UPDATE_SIGNED_URL` replaces it (developer builds only).
const SIGNED: &str = "https://limburgite.com/updates/sonatina/windows.signed.json";
const SIGNED_TEST: &str = "https://limburgite.com/updates/sonatina/test/windows.signed.json";
/// Packages are downloaded only from under this address.
/// `AMS_UPDATE_DOWNLOADS` replaces it (developer builds only, self-checks
/// against a local server).
const DOWNLOADS: &str = "https://dl.limburgite.com/sonatina/";
/// The page offered for "view release page" must be on the website.
const SITE: &str = "https://limburgite.com/";
/// The program folder's subfolder an update is prepared in.
const STAGING: &str = "update";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    nums: [u64; 3],
    pre: Option<String>,
}

impl Version {
    /// "v0.1.1-preview", "0.2", "1.0.0" … Build metadata after '+' is
    /// ignored.
    pub fn parse(text: &str) -> Option<Version> {
        let text = text.trim().trim_start_matches(['v', 'V']);
        let text = text.split('+').next().unwrap_or(text);
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_string()).filter(|p| !p.is_empty())),
            None => (text, None),
        };
        let parts: Vec<&str> = core.split('.').collect();
        if parts.len() > 3 {
            return None;
        }
        let mut nums = [0u64; 3];
        for (i, part) in parts.iter().enumerate() {
            nums[i] = part.parse().ok()?;
        }
        Some(Version { nums, pre })
    }

    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the crate version is a version number")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        self.nums.cmp(&other.nums).then_with(|| match (&self.pre, &other.pre) {
            (None, None) => Ordering::Equal,
            // 0.2.0 comes after 0.2.0-preview.
            (None, Some(_)) => Ordering::Greater,
            (Some(_), None) => Ordering::Less,
            (Some(a), Some(b)) => a.cmp(b),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.nums[0], self.nums[1], self.nums[2])?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Asset {
    pub url: String,
    pub size: u64,
    /// Lowercase hex.
    pub sha256: Option<String>,
    /// SHA-256 of the package's components list, from a signed version
    /// file: only then is the package installed.
    pub components: Option<String>,
}

impl Asset {
    /// Whether the program may download and install it.
    pub fn installable(&self) -> bool {
        self.sha256.is_some() && self.components.is_some() && self.size > 0
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: Version,
    /// The product page, for the browser.
    pub page: String,
    /// YYYY-MM-DD.
    pub date: String,
    /// What changed, in simplified Chinese and English (the website's two
    /// languages).
    notes_zh: String,
    notes_en: String,
    /// The Windows package, when the release has one from the expected place.
    pub asset: Option<Asset>,
}

impl Release {
    /// The page is opened only when it is on the website.
    pub fn page_on_site(&self) -> Option<&str> {
        self.page.starts_with(SITE).then_some(self.page.as_str())
    }

    /// What changed, in Chinese for a Chinese interface (the website has
    /// Simplified only: put into Traditional for that one) and in English
    /// otherwise.
    pub fn notes(&self) -> String {
        self.notes_for(crate::lang::current())
    }

    fn notes_for(&self, interface: crate::lang::Lang) -> String {
        let chinese = matches!(interface, crate::lang::Lang::ZhHans | crate::lang::Lang::ZhHant);
        match (chinese, self.notes_zh.is_empty(), self.notes_en.is_empty()) {
            (true, false, _) | (false, false, true) => crate::chinese::own_for(&self.notes_zh, interface),
            _ => self.notes_en.clone(),
        }
    }
}

fn is_sha256(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The website's version file for Sonatina on Windows:
///
/// ```json
/// {"schema": 1, "product": "sonatina", "version": "0.1.2", "released": "2026-12-06",
///  "notes": {"zh": "…", "en": "…"}, "page": "https://limburgite.com/sonatina/",
///  "packages": [{"kind": "full", "url": "https://dl.limburgite.com/sonatina/0.1.2/….zip",
///                "size": 229297318, "sha256": "…"}]}
/// ```
///
/// A package is offered only from under `downloads`; one without a valid
/// SHA-256 is shown but never installed.
pub fn parse_manifest(json: &str, downloads: &str) -> Result<Release, String> {
    let unreadable = || tr("无法解读官网上的版本信息。").to_string();
    let doc: serde_json::Value = serde_json::from_str(json).map_err(|_| unreadable())?;
    if doc["schema"].as_u64() != Some(1) || doc["product"].as_str() != Some("sonatina") {
        return Err(unreadable());
    }
    let version = doc["version"].as_str().and_then(Version::parse).ok_or_else(unreadable)?;
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().trim().to_string();
    let asset = doc["packages"].as_array().and_then(|packages| {
        packages.iter().filter(|p| p["kind"].as_str() == Some("full")).find_map(|p| {
            let url = p["url"].as_str()?;
            if !url.starts_with(downloads) || !url.to_ascii_lowercase().ends_with(".zip") {
                return None;
            }
            let sha256 = p["sha256"].as_str().map(str::to_ascii_lowercase).filter(|s| is_sha256(s));
            // Not signed: shown, never installed.
            Some(Asset { url: url.to_string(), size: p["size"].as_u64().unwrap_or(0), sha256, components: None })
        })
    });
    Ok(Release {
        version,
        page: text(&doc["page"]),
        date: text(&doc["released"]).chars().take(10).collect(),
        notes_zh: text(&doc["notes"]["zh"]),
        notes_en: text(&doc["notes"]["en"]),
        asset,
    })
}

impl Release {
    fn from_signed(signed: verify::Signed) -> Release {
        Release {
            version: signed.version,
            page: signed.page,
            date: signed.released,
            notes_zh: signed.notes_zh,
            notes_en: signed.notes_en,
            asset: Some(Asset { url: signed.url, size: signed.size, sha256: Some(signed.sha256), components: Some(signed.components) }),
        }
    }
}

/// An address that only a developer build lets the environment change.
fn address(variable: &str, default: &str) -> String {
    ams_core::channel::dev_override(variable).and_then(|v| v.into_string().ok()).unwrap_or_else(|| default.to_string())
}

fn manifest_url() -> String {
    address("AMS_UPDATE_URL", MANIFEST)
}

fn signed_url() -> String {
    address("AMS_UPDATE_SIGNED_URL", if ams_core::channel::is_stable() { SIGNED } else { SIGNED_TEST })
}

fn downloads_prefix() -> String {
    address("AMS_UPDATE_DOWNLOADS", DOWNLOADS)
}

fn agent() -> String {
    format!("Sonatina/{}", env!("CARGO_PKG_VERSION"))
}

/// A program that comes with Windows, by its full path (never one found on
/// PATH).
fn system_tool(name: &str) -> Result<PathBuf, String> {
    // System32 as Windows reports it, not from the environment.
    integrity::system_program(name).ok_or_else(|| tf!("找不到 Windows 自带的 {tool}。", tool = name))
}

/// A command that opens no console window.
fn quiet(program: &Path) -> Command {
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command.stdin(Stdio::null());
    command
}

fn first_line(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default().to_string()
}

/// A version file from the website: `Ok(None)` when it is not there.
fn fetch(url: &str) -> Result<Option<String>, String> {
    let curl = system_tool("curl.exe")?;
    let output = quiet(&curl)
        .args(["-sS", "-L", "--max-time", "20", "-H", "Cache-Control: no-cache", "-A", &agent(), "-w", "\n%{http_code}", url])
        .output()
        .map_err(|e| tf!("无法连接到 limburgite.com：{e}", e = e))?;
    if !output.status.success() {
        return Err(tf!("无法连接到 limburgite.com：{e}", e = first_line(&output.stderr)));
    }
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    match code.trim() {
        "200" => Ok(Some(body.to_string())),
        "404" => Ok(None),
        code => Err(tf!("官网返回了错误 {code}。", code = code)),
    }
}

/// What the website says about the newest version: the signed file when
/// this build has keys and the website has one, else the plain file (shown,
/// never installed). A signed file that fails a check is refused outright,
/// with the reason; the plain file is not read in its place.
fn check_now() -> Result<Release, String> {
    let downloads = downloads_prefix();
    let keys = keys::trusted();
    if !keys.is_empty() {
        if let Some(json) = fetch(&signed_url())? {
            let seen = verify::Seen::open();
            let channel = keys::manifest_channel();
            let expect = verify::Expect { channel, downloads: &downloads };
            let signed = verify::check(&json, &keys, &expect, verify::now(), seen.get(channel)).map_err(|refusal| refusal.text())?;
            seen.remember(channel, signed.signed_at);
            eprintln!("update: version file {} signed by {}", signed.version, signed.keyid);
            return Ok(Release::from_signed(signed));
        }
    }
    match fetch(&manifest_url())? {
        Some(json) => parse_manifest(&json, &downloads),
        None => Err(tr("官网上还没有 Sonatina 的版本信息。").to_string()),
    }
}

/// One sentence for a package that cannot be used. `repair`: the user
/// chose it to repair this program (rather than an update download).
pub fn package_problem(e: &PackageError, repair: bool) -> String {
    match e {
        PackageError::Unlisted { program: true, .. } => tr("安装包里有不属于 Sonatina 的程序文件，为了安全，没有使用。").to_string(),
        PackageError::Unlisted { program: false, .. } => tr("安装包里有多余的文件，没有使用。").to_string(),
        PackageError::Space { .. } => tr("磁盘空间不足。").to_string(),
        PackageError::Version { .. } if repair => tr("这不是当前版本的 Sonatina 安装包。请选择同一版本的安装包。").to_string(),
        PackageError::Version { .. } | PackageError::ListNotSigned => tr("安装包与已签名的版本信息不符，可能被篡改，未使用。").to_string(),
        PackageError::Untrusted => tr("此安装包与当前程序不匹配，未使用。").to_string(),
        PackageError::Io(e) => tf!("解压失败：{e}", e = e),
        PackageError::Zip(_) | PackageError::NoList | PackageError::List(_) | PackageError::Missing(_) | PackageError::Changed(_) => {
            tr("安装包已损坏或不完整，没有使用。").to_string()
        }
    }
}

/// The folder the program runs from.
pub fn program_dir() -> Option<PathBuf> {
    std::env::current_exe().ok()?.parent().map(Path::to_path_buf)
}

/// Why this copy cannot update itself, if it cannot.
pub fn install_problem() -> Option<String> {
    let Some(dir) = program_dir() else {
        return Some(tr("程序所在的文件夹无法写入，不能在程序内更新。请前往发布页下载新版并手动替换。").to_string());
    };
    if dir.to_string_lossy().to_ascii_lowercase().contains(r"\windowsapps\") {
        return Some(tr("这个版本由 Microsoft Store 负责更新。").to_string());
    }
    let probe = dir.join(".sonatina-write-test");
    match fs::write(&probe, b"") {
        Ok(()) => {
            let _ = fs::remove_file(&probe);
            None
        }
        Err(_) => Some(tr("程序所在的文件夹无法写入，不能在程序内更新。请前往发布页下载新版并手动替换。").to_string()),
    }
}

enum Msg {
    Checked(Result<Release, String>),
    Progress(u64),
    Prepared(Result<PathBuf, String>),
}

/// The background work's way back: every message also asks the window for
/// a frame, so that it is taken in even when nobody touches the window
/// (`--update`, or the window behind others).
struct Report {
    tx: Sender<Msg>,
    ctx: egui::Context,
}

impl Report {
    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }
}

pub enum State {
    Idle,
    Checking,
    /// Nothing newer than this program.
    Latest,
    Newer(Release),
    Downloading { done: u64, total: u64 },
    /// Downloaded, checked and unpacked: a restart finishes it.
    Ready { version: Version, staged: PathBuf },
    Failed(String),
}

pub struct Updater {
    pub state: State,
    /// Why this copy cannot install updates itself (worked out once, when a
    /// newer version is found).
    pub problem: Option<String>,
    release: Option<Release>,
    rx: Option<Receiver<Msg>>,
    cancel: Arc<AtomicBool>,
}

impl Default for Updater {
    fn default() -> Self {
        Updater { state: State::Idle, problem: None, release: None, rx: None, cancel: Arc::new(AtomicBool::new(false)) }
    }
}

impl Updater {
    /// Self-checks, without going online: `settings-update-refused` shows a
    /// version file that failed its signature check, and
    /// `settings-update-unsigned` a newer version known only from the plain
    /// version file.
    pub fn for_show(screen: &str) -> Updater {
        let mut updater = Updater::default();
        match screen {
            "settings-update-refused" => updater.state = State::Failed(verify::Refusal::BadSignature.text()),
            "settings-update-unsigned" => {
                let mut version = Version::current();
                version.nums[2] += 1;
                version.pre = None;
                let asset = Asset { url: format!("{DOWNLOADS}{version}/Sonatina-{version}-windows-x64.zip"), size: 230 << 20, sha256: Some("0".repeat(64)), components: None };
                let release = Release { version, page: format!("{SITE}sonatina/"), date: "2027-01-10".into(), notes_zh: String::new(), notes_en: String::new(), asset: Some(asset) };
                updater.release = Some(release.clone());
                updater.state = State::Newer(release);
            }
            _ => {}
        }
        updater
    }

    pub fn busy(&self) -> bool {
        matches!(self.state, State::Checking | State::Downloading { .. })
    }

    pub fn check(&mut self, ctx: &egui::Context) {
        // With no trusted publisher, direct the user to the community releases.
        if keys::trusted().is_empty() {
            ctx.open_url(egui::OpenUrl::new_tab("https://github.com/Limburgite/Sonatina-Public/releases"));
            return;
        }
        if self.busy() {
            return;
        }
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.state = State::Checking;
        let report = Report { tx, ctx: ctx.clone() };
        std::thread::spawn(move || report.send(Msg::Checked(check_now())));
    }

    /// Downloads, checks and unpacks the newer version found by [`check`].
    pub fn download(&mut self, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        let Some(release) = self.release.clone() else { return };
        let Some(asset) = release.asset.clone().filter(Asset::installable) else { return };
        let (tx, rx) = channel();
        self.rx = Some(rx);
        self.cancel = Arc::new(AtomicBool::new(false));
        let cancel = self.cancel.clone();
        self.state = State::Downloading { done: 0, total: asset.size };
        let report = Report { tx, ctx: ctx.clone() };
        std::thread::spawn(move || {
            let result = prepare(&asset, &release.version, &report, &cancel);
            report.send(Msg::Prepared(result));
        });
    }

    pub fn cancel(&self) {
        self.cancel.store(true, SeqCst);
    }

    /// Takes in what the background work reported.
    pub fn poll(&mut self) {
        let Some(rx) = self.rx.take() else { return };
        loop {
            match rx.try_recv() {
                Ok(Msg::Checked(result)) => {
                    self.state = match result {
                        Ok(release) if release.version > Version::current() => {
                            self.problem = install_problem();
                            self.release = Some(release.clone());
                            State::Newer(release)
                        }
                        Ok(_) => State::Latest,
                        Err(e) => State::Failed(e),
                    };
                    return;
                }
                Ok(Msg::Progress(bytes)) => {
                    if let State::Downloading { done, .. } = &mut self.state {
                        *done = bytes;
                    }
                }
                Ok(Msg::Prepared(result)) => {
                    self.state = match (result, &self.release) {
                        (Ok(staged), Some(release)) => State::Ready { version: release.version.clone(), staged },
                        (Ok(_), None) => State::Idle,
                        (Err(e), _) => State::Failed(e),
                    };
                    return;
                }
                Err(TryRecvError::Empty) => {
                    self.rx = Some(rx);
                    return;
                }
                // The work stopped without a word (it should not happen):
                // do not leave the settings showing it as still running.
                Err(TryRecvError::Disconnected) => {
                    if self.busy() {
                        self.state = State::Failed(tf!("更新没有完成，旧版本照常可用：{e}", e = "panic"));
                    }
                    return;
                }
            }
        }
    }

    /// Starts the new version to put itself in place; the caller closes
    /// this window when this succeeds.
    pub fn restart(&self) -> Result<(), String> {
        let State::Ready { staged, .. } = &self.state else { return Err(String::new()) };
        let dir = program_dir().ok_or_else(|| tf!("无法启动新版本：{e}", e = "current_exe"))?;
        quiet(&staged.join("Sonatina.exe"))
            .arg("--apply-update")
            .arg(&dir)
            .current_dir(staged)
            .spawn()
            .map(|_| ())
            .map_err(|e| tf!("无法启动新版本：{e}", e = e))
    }
}

/// Download, check and unpack; returns the unpacked program folder.
fn prepare(asset: &Asset, version: &Version, progress: &Report, cancel: &AtomicBool) -> Result<PathBuf, String> {
    let (Some(expected), Some(components)) = (asset.sha256.clone(), asset.components.clone()) else {
        return Err(tr("官网上的版本信息没有签名。为确保安全，不在程序内安装，请前往发布页下载。").to_string());
    };
    let not_writable = || tr("程序所在的文件夹无法写入，不能在程序内更新。请前往发布页下载新版并手动替换。").to_string();
    let dir = program_dir().ok_or_else(not_writable)?.join(STAGING);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|_| not_writable())?;
    }
    fs::create_dir_all(&dir).map_err(|_| not_writable())?;
    // Room for the download and the unpacked copy, with some to spare.
    if integrity::free_space(&dir).is_some_and(|free| free < asset.size.saturating_mul(5) / 2) {
        let _ = fs::remove_dir_all(&dir);
        return Err(tr("磁盘空间不足。").to_string());
    }

    let part = dir.join("download.part");
    let curl = system_tool("curl.exe")?;
    let mut child = quiet(&curl)
        .args(["-sS", "-L", "--fail", "--max-time", "7200", "-A", &agent(), "-o"])
        .arg(&part)
        .arg(&asset.url)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| tf!("下载失败：{e}", e = e))?;
    let status = loop {
        std::thread::sleep(Duration::from_millis(200));
        if cancel.load(SeqCst) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_dir_all(&dir);
            return Err(tr("下载已取消。").to_string());
        }
        progress.send(Msg::Progress(fs::metadata(&part).map(|m| m.len()).unwrap_or(0)));
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(tf!("下载失败：{e}", e = e)),
        }
    };
    if !status.success() {
        let mut err = Vec::new();
        if let Some(mut stderr) = child.stderr.take() {
            let _ = std::io::Read::read_to_end(&mut stderr, &mut err);
        }
        let _ = fs::remove_dir_all(&dir);
        return Err(tf!("下载失败：{e}", e = first_line(&err)));
    }
    let staged = unpack_checked(&part, &expected, asset.size, &components, version, &dir.join("new").join("Sonatina"));
    if staged.is_err() {
        let _ = fs::remove_dir_all(&dir);
    } else {
        let _ = fs::remove_file(&part);
    }
    staged
}

/// Checks the downloaded package `zip` against the signed size and SHA-256
/// and unpacks it into `into`: everything through one handle that stops
/// the file from being changed in between, only the files of the signed
/// components list, and the new Sonatina.exe must be `version`.
fn unpack_checked(zip: &Path, sha256: &str, size: u64, components: &str, version: &Version, into: &Path) -> Result<PathBuf, String> {
    let mut pinned = integrity::pin(zip).map_err(|e| tf!("下载失败：{e}", e = e))?;
    if !pinned.matches(size, sha256).unwrap_or(false) {
        return Err(tr("下载的文件校验不符，已经删除。").to_string());
    }
    let reader = pinned.file().try_clone().map_err(|e| tf!("解压失败：{e}", e = e))?;
    let mut package = Package::open(reader, Some(components)).map_err(|e| package_problem(&e, false))?;
    if Version::parse(&package.list.version).as_ref() != Some(version) {
        return Err(package_problem(&PackageError::Version { found: package.list.version.clone(), wanted: version.to_string() }, false));
    }
    package.extract_all(into).map_err(|e| package_problem(&e, false))?;
    // The program that will run must be the version that was signed.
    let exe = fs::read(into.join("Sonatina.exe")).map_err(|_| tr("安装包里没有 Sonatina.exe。").to_string())?;
    if verify::exe_version(&exe) != Some(version.nums) {
        return Err(package_problem(&PackageError::Version { found: String::new(), wanted: version.to_string() }, false));
    }
    Ok(into.to_path_buf())
}

/// Every file under `dir`, relative to `root`, in a stable order.
fn files_under(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            files_under(root, &path, out)?;
        } else {
            out.push(path.strip_prefix(root).expect("under the root").to_path_buf());
        }
    }
    Ok(())
}

fn old_copy(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".old");
    PathBuf::from(name)
}

/// Whether `from`, the folder of the running program, is where an update
/// of the program folder `to` is unpacked (`<to>\update\new\…`): the only
/// case in which `--apply-update` does anything.
pub fn is_staged(from: &Path, to: &Path) -> bool {
    match (fs::canonicalize(from), fs::canonicalize(to.join(STAGING).join("new"))) {
        (Ok(from), Ok(staging)) => from.starts_with(&staging),
        _ => false,
    }
}

/// What a newly unpacked program folder must be before it is put in
/// place: its components list for `version`, every listed file whole, and
/// nothing else in it.
fn check_staged(from: &Path, version: &Version) -> Result<Components, String> {
    let list = match Components::load(from) {
        Some(Ok(list)) => list,
        Some(Err(e)) => return Err(e),
        None => return Err(format!("{COMPONENTS} is missing")),
    };
    if Version::parse(&list.version).as_ref() != Some(version) {
        return Err(format!("the package is {}, not {version}", list.version));
    }
    if let Some(bad) = integrity::check_full(from, &list).into_iter().find(|f| f.check != integrity::Check::Fine) {
        return Err(format!("{} does not match the components list", bad.path));
    }
    let mut files = Vec::new();
    files_under(from, from, &mut files).map_err(|e| e.to_string())?;
    for rel in files {
        let rel = rel.to_string_lossy().replace('\\', "/");
        if integrity::fold(&rel) != COMPONENTS && list.get(&rel).is_none() {
            return Err(format!("{rel} is not on the components list"));
        }
    }
    Ok(list)
}

/// Run by the new version (`--apply-update`), from the unpacked package in
/// `from`: checks it once more, then puts it over the program folder `to`.
pub fn apply(from: &Path, to: &Path) -> Result<(), String> {
    if !is_staged(from, to) {
        return Err("not started by an update".into());
    }
    let list = check_staged(from, &Version::current())?;
    // The old program's .exe stays locked while it runs.
    let exe = to.join("Sonatina.exe");
    let deadline = Instant::now() + Duration::from_secs(60);
    while exe.exists() && fs::OpenOptions::new().write(true).open(&exe).is_err() {
        if Instant::now() > deadline {
            return Err(format!("{} is still in use", exe.display()));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    install(from, to, &list)
}

/// One file of an update in progress, in the journal.
#[derive(serde::Serialize, serde::Deserialize)]
struct Placing {
    path: String,
    size: u64,
    sha256: String,
    /// The program folder had this file before (it is kept as .old).
    had_old: bool,
}

fn journal_path(to: &Path) -> PathBuf {
    to.join(STAGING).join("apply.json")
}

/// Copies the listed files (and the list) from `from` over the program
/// folder `to`. All or nothing: a file it replaces is kept as .old until
/// every file is in, and put back if one fails. Sonatina.exe goes last, so
/// that a program cut off half way still starts as the old version and
/// undoes it ([`recover`]).
fn install(from: &Path, to: &Path, list: &Components) -> Result<(), String> {
    let list_bytes = fs::read(from.join(COMPONENTS)).map_err(|e| e.to_string())?;
    let mut files: Vec<Placing> = list
        .files
        .iter()
        .map(|f| Placing { path: f.path.clone(), size: f.size, sha256: f.sha256.to_ascii_lowercase(), had_old: false })
        .chain(Some(Placing { path: COMPONENTS.into(), size: list_bytes.len() as u64, sha256: ams_core::zip::sha256_bytes(&list_bytes), had_old: false }))
        .collect();
    files.sort_by_key(|f| integrity::fold(&f.path) == "sonatina.exe");
    for file in &mut files {
        let rel = integrity::safe_relative(&file.path).ok_or_else(|| format!("unsafe path {}", file.path))?;
        file.had_old = to.join(rel).exists();
    }
    // Written through before the first file is touched.
    let journal = journal_path(to);
    let written = journal.parent().map_or(Ok(()), fs::create_dir_all).and_then(|()| {
        let mut out = fs::File::create(&journal)?;
        std::io::Write::write_all(&mut out, &serde_json::to_vec(&files).unwrap_or_default())?;
        out.sync_all()
    });
    written.map_err(|e| format!("{}: {e}", journal.display()))?;

    let mut placed: Vec<(PathBuf, bool)> = Vec::new();
    let mut failure = None;
    for file in &files {
        let rel = integrity::safe_relative(&file.path).expect("checked above");
        let target = to.join(&rel);
        if file.had_old {
            let old = old_copy(&target);
            let _ = fs::remove_file(&old);
            if let Err(e) = fs::rename(&target, &old) {
                failure = Some(format!("{}: {e}", target.display()));
                break;
            }
        }
        placed.push((target.clone(), file.had_old));
        let copied = target.parent().map_or(Ok(()), fs::create_dir_all).and_then(|_| fs::copy(from.join(&rel), &target).map(|_| ()));
        if let Err(e) = copied {
            failure = Some(format!("{}: {e}", target.display()));
            break;
        }
    }
    let result = match failure {
        None => {
            for (target, had_old) in &placed {
                if *had_old {
                    let _ = fs::remove_file(old_copy(target));
                }
            }
            Ok(())
        }
        Some(e) => {
            for (target, had_old) in placed.iter().rev() {
                let _ = fs::remove_file(target);
                if *had_old {
                    let _ = fs::rename(old_copy(target), target);
                }
            }
            Err(e)
        }
    };
    let _ = fs::remove_file(&journal);
    result
}

/// What `recover` passes on as the reason an update did not finish: the
/// app says it in the user's language.
pub const INTERRUPTED: &str = "interrupted";

/// At start, before anything else: an update the computer was turned off
/// in (its journal is still there) is finished when every new file is
/// already in place and whole, and undone otherwise. `Some(true)`: it was
/// finished; `Some(false)`: the old version was put back.
pub fn recover() -> Option<bool> {
    recover_in(&program_dir()?)
}

fn recover_in(to: &Path) -> Option<bool> {
    let journal = journal_path(to);
    let bytes = fs::read(&journal).ok()?;
    let _ = fs::remove_file(&journal);
    let files: Vec<Placing> = serde_json::from_slice(&bytes).ok()?;
    let whole = |file: &Placing| {
        integrity::safe_relative(&file.path)
            .and_then(|rel| integrity::pin(&to.join(rel)).ok())
            .is_some_and(|mut pinned| pinned.matches(file.size, &file.sha256).unwrap_or(false))
    };
    let complete = files.iter().all(whole);
    for file in &files {
        let Some(rel) = integrity::safe_relative(&file.path) else { continue };
        let target = to.join(rel);
        let old = old_copy(&target);
        if complete {
            let _ = fs::remove_file(&old);
        } else if old.exists() {
            let _ = fs::remove_file(&target);
            let _ = fs::rename(&old, &target);
        } else if !file.had_old {
            let _ = fs::remove_file(&target);
        }
    }
    Some(complete)
}

/// After an update the new program starts from its usual place: the
/// unpacked copy it was started from is removed (it may take a moment to
/// exit, so this retries in the background).
pub fn clean_up() {
    let Some(dir) = program_dir().map(|d| d.join(STAGING)) else { return };
    if !dir.exists() {
        return;
    }
    std::thread::spawn(move || {
        for _ in 0..40 {
            if !dir.exists() || fs::remove_dir_all(&dir).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const PREFIX: &str = "https://dl.limburgite.com/sonatina/";

    #[test]
    fn versions_are_ordered_like_releases() {
        let v = |s| Version::parse(s).unwrap();
        assert!(v("0.1.0") < v("0.1.1-preview"));
        assert!(v("0.1.1-preview") < v("0.1.1"));
        assert!(v("v0.1.1") < v("0.2"));
        assert_eq!(v("v0.2"), v("0.2.0"));
        assert_eq!(v("1.2.3+build7").to_string(), "1.2.3");
        assert_eq!(v("v0.1.1-preview").to_string(), "0.1.1-preview");
        assert!(Version::parse("preview").is_none());
        assert!(Version::parse("1.2.3.4").is_none());
        // A preview of the version this program is does not count as newer.
        assert!(v(&format!("v{}-preview", env!("CARGO_PKG_VERSION"))) < Version::current());
    }

    /// A version file as the website publishes it.
    fn manifest(product: &str, version: &str, packages: &str) -> String {
        format!(
            r#"{{"schema":1,"product":"{product}","version":"{version}","build":3,"released":"2026-12-06",
"notes":{{"zh":"中文说明","en":"English notes"}},"page":"https://limburgite.com/sonatina/","packages":[{packages}]}}"#
        )
    }

    fn package(kind: &str, url: &str, sha256: &str) -> String {
        format!(r#"{{"kind":"{kind}","url":"{url}","size":1234,"sha256":"{sha256}"}}"#)
    }

    #[test]
    fn the_version_and_its_package_are_read_from_the_website_file() {
        let hash = "AB".repeat(32);
        let json = manifest(
            "sonatina",
            "0.2.0",
            &format!("{},{}", package("app", &format!("{PREFIX}0.2.0/app.zip"), &"cd".repeat(32)), package("full", &format!("{PREFIX}0.2.0/Sonatina-0.2.0-windows-x64.zip"), &hash)),
        );
        let release = parse_manifest(&json, PREFIX).unwrap();
        assert_eq!(release.version, Version::parse("0.2.0").unwrap());
        assert_eq!(release.date, "2026-12-06");
        assert_eq!(release.page_on_site(), Some("https://limburgite.com/sonatina/"));
        assert!(!release.notes().is_empty());
        use crate::lang::Lang;
        assert_eq!([Lang::ZhHans, Lang::ZhHant, Lang::En, Lang::Fr].map(|l| release.notes_for(l)), ["中文说明", "中文說明", "English notes", "English notes"]);
        let package = release.asset.unwrap();
        assert!(package.url.ends_with("/0.2.0/Sonatina-0.2.0-windows-x64.zip"), "the full package, not the app-only one");
        assert_eq!(package.size, 1234);
        assert_eq!(package.sha256.unwrap(), "ab".repeat(32));
    }

    #[test]
    fn a_package_from_elsewhere_is_not_offered() {
        let json = manifest("sonatina", "0.2.0", &package("full", "https://example.com/sonatina/Sonatina.zip", &"ab".repeat(32)));
        assert!(parse_manifest(&json, PREFIX).unwrap().asset.is_none());
        let json = manifest("sonatina", "0.2.0", &package("full", &format!("{PREFIX}0.2.0/Sonatina.exe"), &"ab".repeat(32)));
        assert!(parse_manifest(&json, PREFIX).unwrap().asset.is_none(), "only a zip");
    }

    #[test]
    fn a_package_without_a_valid_checksum_is_not_installable() {
        for sha in ["", "not a hash", &"ab".repeat(31)] {
            let json = manifest("sonatina", "0.2.0", &package("full", &format!("{PREFIX}0.2.0/x.zip"), sha));
            assert!(parse_manifest(&json, PREFIX).unwrap().asset.unwrap().sha256.is_none(), "{sha:?}");
        }
    }

    #[test]
    fn another_products_file_and_rubbish_are_errors() {
        assert!(parse_manifest(&manifest("larimar", "9.0.0", ""), PREFIX).is_err());
        assert!(parse_manifest(&manifest("sonatina", "soon", ""), PREFIX).is_err());
        assert!(parse_manifest(&manifest("sonatina", "0.2.0", "").replace(r#""schema":1"#, r#""schema":2"#), PREFIX).is_err());
        assert!(parse_manifest("<html>", PREFIX).is_err());
        assert!(parse_manifest("[]", PREFIX).is_err());
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// The components list of the files in `dir` (all of them), for
    /// `version`, written into `dir`.
    fn list_folder(dir: &Path, version: &str) -> Components {
        let mut files = Vec::new();
        files_under(dir, dir, &mut files).unwrap();
        let files = files
            .into_iter()
            .map(|rel| {
                let bytes = fs::read(dir.join(&rel)).unwrap();
                integrity::Component { path: rel.to_string_lossy().replace('\\', "/"), size: bytes.len() as u64, sha256: ams_core::zip::sha256_bytes(&bytes), kind: String::new() }
            })
            .collect();
        let list = Components { schema: 1, product: "sonatina".into(), version: version.into(), channel: "test".into(), build: "t".into(), files };
        fs::write(dir.join(COMPONENTS), serde_json::to_vec(&list).unwrap()).unwrap();
        list
    }

    /// A stand-in Sonatina.exe that carries a version resource.
    fn exe(version: [u32; 3]) -> Vec<u8> {
        let mut bytes = b"MZ a program".to_vec();
        bytes.extend_from_slice(&[0xBD, 0x04, 0xEF, 0xFE, 0x00, 0x00, 0x01, 0x00]);
        bytes.extend_from_slice(&((version[0] << 16) | version[1]).to_le_bytes());
        bytes.extend_from_slice(&(version[2] << 16).to_le_bytes());
        bytes
    }

    #[test]
    fn an_update_replaces_the_listed_files_and_keeps_the_rest() {
        let temp = tempfile::tempdir().unwrap();
        let (from, to) = (temp.path().join("new"), temp.path().join("program"));
        write(&from.join("Sonatina.exe"), "new exe");
        write(&from.join("models/htdemucs/model.onnx"), "new model");
        write(&from.join("使用说明.txt"), "new notes");
        let list = list_folder(&from, "0.2.0");
        write(&to.join("Sonatina.exe"), "old exe");
        write(&to.join("models/htdemucs/model.onnx"), "old model");
        write(&to.join("models/ace-music-v1-flash/dit/config.json"), "the user's composer model");
        write(&to.join("acestep-runtime/python.exe"), "the user's runtime");
        install(&from, &to, &list).unwrap();
        assert_eq!(fs::read_to_string(to.join("Sonatina.exe")).unwrap(), "new exe");
        assert_eq!(fs::read_to_string(to.join("models/htdemucs/model.onnx")).unwrap(), "new model");
        assert_eq!(fs::read_to_string(to.join("使用说明.txt")).unwrap(), "new notes");
        assert_eq!(fs::read(to.join(COMPONENTS)).unwrap(), fs::read(from.join(COMPONENTS)).unwrap(), "the new list is in place");
        assert_eq!(fs::read_to_string(to.join("models/ace-music-v1-flash/dit/config.json")).unwrap(), "the user's composer model");
        assert_eq!(fs::read_to_string(to.join("acestep-runtime/python.exe")).unwrap(), "the user's runtime");
        assert!(!to.join("Sonatina.exe.old").exists() && !to.join("models/htdemucs/model.onnx.old").exists(), "no .old files are left");
        assert!(!journal_path(&to).exists(), "the journal goes when the update is done");
    }

    #[test]
    fn a_failed_update_puts_the_old_files_back() {
        let temp = tempfile::tempdir().unwrap();
        let (from, to) = (temp.path().join("new"), temp.path().join("program"));
        // "0.txt" is copied first, then "a/b.txt" fails: in the program
        // folder "a" is a file, so the folder cannot be made.
        write(&from.join("0.txt"), "new");
        write(&from.join("a/b.txt"), "new");
        let list = list_folder(&from, "0.2.0");
        write(&to.join("0.txt"), "old");
        write(&to.join("a"), "a file in the way");
        assert!(install(&from, &to, &list).is_err());
        assert_eq!(fs::read_to_string(to.join("0.txt")).unwrap(), "old");
        assert!(!to.join("0.txt.old").exists());
        assert_eq!(fs::read_to_string(to.join("a")).unwrap(), "a file in the way");
        assert!(!to.join(COMPONENTS).exists() && !journal_path(&to).exists());
    }

    #[test]
    fn the_new_program_puts_itself_in_place_only_from_the_update_folder_after_a_second_check() {
        let temp = tempfile::tempdir().unwrap();
        let to = temp.path().join("program");
        let from = to.join("update/new/Sonatina");
        write(&from.join("Sonatina.exe"), "new exe");
        write(&from.join("onnxruntime/onnxruntime.dll"), "new runtime");
        let version = Version::current();
        list_folder(&from, &version.to_string());
        assert!(is_staged(&from, &to));
        assert!(!is_staged(&to, &to), "the program folder itself is not an update");
        assert!(!is_staged(&from, &temp.path().join("elsewhere")), "nor is any folder the command line names");
        assert!(apply(&to, &to).is_err());
        assert!(check_staged(&from, &version).is_ok());
        // Changed after it was unpacked: refused.
        write(&from.join("onnxruntime/onnxruntime.dll"), "new runtimf");
        assert!(check_staged(&from, &version).unwrap_err().contains("onnxruntime/onnxruntime.dll"));
        write(&from.join("onnxruntime/onnxruntime.dll"), "new runtime");
        // A program or library added that the list does not name.
        write(&from.join("onnxruntime/version.dll"), "planted");
        assert!(check_staged(&from, &version).unwrap_err().contains("version.dll"));
        fs::remove_file(from.join("onnxruntime/version.dll")).unwrap();
        // Another version than this program.
        assert!(check_staged(&from, &Version::parse("9.9.9").unwrap()).is_err());
    }

    #[test]
    fn an_update_cut_short_is_undone_or_finished_at_the_next_start() {
        let temp = tempfile::tempdir().unwrap();
        let to = temp.path().join("program");
        let from = temp.path().join("new");
        write(&from.join("a.txt"), "new a");
        write(&from.join("b.txt"), "new b");
        write(&from.join("Sonatina.exe"), "new exe");
        let list = list_folder(&from, "0.2.0");
        let start = |to: &Path| {
            fs::remove_dir_all(to).ok();
            write(&to.join("a.txt"), "old a");
            write(&to.join("b.txt"), "old b");
            write(&to.join("Sonatina.exe"), "old exe");
        };
        // Turned off after a.txt was replaced: the old a.txt is back, the
        // new file that the old version did not have is gone.
        start(&to);
        install(&from, &to, &list).unwrap();
        let journal = serde_json::to_vec(&list.files.iter().map(|f| Placing { path: f.path.clone(), size: f.size, sha256: f.sha256.clone(), had_old: true }).collect::<Vec<_>>()).unwrap();
        start(&to);
        fs::rename(to.join("a.txt"), to.join("a.txt.old")).unwrap();
        write(&to.join("a.txt"), "new a");
        write(&journal_path(&to), &String::from_utf8(journal.clone()).unwrap());
        assert_eq!(recover_in(&to), Some(false));
        assert_eq!(fs::read_to_string(to.join("a.txt")).unwrap(), "old a");
        assert_eq!(fs::read_to_string(to.join("Sonatina.exe")).unwrap(), "old exe");
        assert!(!to.join("a.txt.old").exists() && !journal_path(&to).exists());
        // Turned off after the last file but before the clean-up: finished.
        start(&to);
        for f in ["a.txt", "b.txt", "Sonatina.exe"] {
            fs::rename(to.join(f), to.join(format!("{f}.old"))).unwrap();
            fs::copy(from.join(f), to.join(f)).unwrap();
        }
        write(&journal_path(&to), &String::from_utf8(journal).unwrap());
        assert_eq!(recover_in(&to), Some(true));
        assert_eq!(fs::read_to_string(to.join("Sonatina.exe")).unwrap(), "new exe");
        assert!(!to.join("Sonatina.exe.old").exists() && !to.join("a.txt.old").exists());
        // Nothing to do on an ordinary start, and an unreadable journal
        // changes nothing.
        assert_eq!(recover_in(&to), None);
        write(&journal_path(&to), "{not json");
        assert_eq!(recover_in(&to), None);
        assert_eq!(fs::read_to_string(to.join("a.txt")).unwrap(), "new a");
    }

    #[test]
    fn a_download_is_unpacked_only_when_it_is_what_was_signed() {
        use ams_core::zip::testing::{zip, Item};
        let temp = tempfile::tempdir().unwrap();
        let src = temp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("Sonatina.exe"), exe([0, 2, 0])).unwrap();
        write(&src.join("使用说明.txt"), "说明");
        list_folder(&src, "0.2.0");
        let read = |name: &str| fs::read(src.join(name)).unwrap();
        let (program, notes, list) = (read("Sonatina.exe"), read("使用说明.txt"), read(COMPONENTS));
        let package = |extra: &[Item]| {
            let mut items = vec![Item::file("Sonatina/components.json", &list), Item::file("Sonatina/Sonatina.exe", &program), Item::file("Sonatina/使用说明.txt", &notes)];
            items.extend(extra.iter().map(|i| Item { name: i.name, data: i.data, deflate: i.deflate, made_by: i.made_by, external: i.external }));
            zip(&items)
        };
        let save = |bytes: &[u8]| {
            let path = temp.path().join("download.part");
            fs::write(&path, bytes).unwrap();
            (path, ams_core::zip::sha256_bytes(bytes), bytes.len() as u64)
        };
        let list_sha = ams_core::zip::sha256_bytes(&list);
        let v = Version::parse("0.2.0").unwrap();
        let into = temp.path().join("new/Sonatina");

        let (zip_path, sha, size) = save(&package(&[]));
        assert_eq!(unpack_checked(&zip_path, &sha, size, &list_sha, &v, &into).unwrap(), into);
        assert_eq!(fs::read_to_string(into.join("使用说明.txt")).unwrap(), "说明");
        fs::remove_dir_all(&into).unwrap();
        // Not the signed file, not the signed list, not the signed version.
        assert!(unpack_checked(&zip_path, &"00".repeat(32), size, &list_sha, &v, &into).is_err());
        assert!(unpack_checked(&zip_path, &sha, size + 1, &list_sha, &v, &into).is_err());
        assert!(unpack_checked(&zip_path, &sha, size, &"00".repeat(32), &v, &into).is_err());
        assert!(unpack_checked(&zip_path, &sha, size, &list_sha, &Version::parse("0.3.0").unwrap(), &into).is_err());
        // A library, a link or a way out of the folder added to the package
        // (and signed, as a compromised build would): nothing is unpacked.
        for extra in [Item::file("Sonatina/version.dll", b"MZ planted"), Item::link("Sonatina/onnxruntime", b"C:\\Windows"), Item::file("Sonatina/../evil.txt", b"x")] {
            let (zip_path, sha, size) = save(&package(&[extra]));
            assert!(unpack_checked(&zip_path, &sha, size, &list_sha, &v, &into).is_err());
            assert!(!into.join("Sonatina.exe").exists() && !temp.path().join("new/evil.txt").exists());
        }
        // The list names 0.2.0 but the program inside is another version.
        let older = temp.path().join("older");
        fs::create_dir_all(&older).unwrap();
        fs::write(older.join("Sonatina.exe"), exe([0, 1, 9])).unwrap();
        list_folder(&older, "0.2.0");
        let (old_program, old_list) = (fs::read(older.join("Sonatina.exe")).unwrap(), fs::read(older.join(COMPONENTS)).unwrap());
        let (zip_path, sha, size) = save(&zip(&[Item::file("Sonatina/components.json", &old_list), Item::file("Sonatina/Sonatina.exe", &old_program)]));
        assert!(unpack_checked(&zip_path, &sha, size, &ams_core::zip::sha256_bytes(&old_list), &v, &into).is_err());
    }
}
