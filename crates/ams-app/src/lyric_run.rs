//! Running a helper program that holds a model: with time limits, a cancel
//! that works at every moment, and nothing left of it afterwards.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Why a program was stopped or is no use. None of this is shown.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Trouble {
    Cancelled,
    /// It wrote nothing for as long as it was given.
    Silent,
    /// It did not end in time.
    Slow,
    /// It could not be started, or ended with an error.
    Failed(String),
    /// A file of the package is not the one it should be: not started.
    Damaged,
}

#[derive(Clone, Copy)]
pub(crate) struct Limits {
    /// Until it writes anything at all.
    pub first: Option<Duration>,
    pub whole: Duration,
}

/// Where the last run of a local lyric tool left what it said.
pub(crate) fn log_path() -> PathBuf {
    std::env::temp_dir().join("Sonatina").join("lyric-tools.log")
}

/// A program and everything it starts, as one: ended together, and ended by
/// Windows when Sonatina is gone, however that happened.
#[cfg(all(windows, target_pointer_width = "64"))]
pub(crate) struct Group {
    job: windows::Win32::Foundation::HANDLE,
    /// Every process seen in it so far, by its number.
    seen: Vec<(usize, windows::Win32::Foundation::HANDLE)>,
}

// SAFETY: the handles belong to the whole program, not to a thread.
#[cfg(all(windows, target_pointer_width = "64"))]
unsafe impl Send for Group {}

#[cfg(all(windows, target_pointer_width = "64"))]
impl Group {
    fn of(child: &Child) -> Option<Group> {
        use std::os::windows::io::AsRawHandle;
        Self::with(windows::Win32::Foundation::HANDLE(child.as_raw_handle()))
    }
    /// A program that was started elsewhere, right after its start: what it
    /// starts from now on belongs to it.
    pub(crate) fn of_process(id: u32) -> Option<Group> {
        use windows::Win32::{Foundation::CloseHandle, System::Threading::{OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE}};
        // SAFETY: the handle is closed here, once.
        unsafe {
            let process = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, false, id).ok()?;
            let group = Self::with(process);
            let _ = CloseHandle(process);
            group
        }
    }
    fn with(process: windows::Win32::Foundation::HANDLE) -> Option<Group> {
        use windows::{core::PCWSTR, Win32::System::JobObjects::*};
        // SAFETY: a new job object, closed once by Drop; the structure is
        // of the kind and size that is said; the process's handle is open.
        unsafe {
            let group = Group { job: CreateJobObjectW(None, PCWSTR::null()).ok()?, seen: Vec::new() };
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(group.job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size_of_val(&limits) as u32).ok()?;
            AssignProcessToJobObject(group.job, process).ok()?;
            Some(group)
        }
    }
    /// Takes note of the processes that are in it now, so that their end can
    /// be waited for: a job object already counts none while the last one
    /// is still giving back its files and its memory.
    pub(crate) fn look(&mut self) {
        use windows::Win32::System::{JobObjects::*, Threading::{OpenProcess, PROCESS_SYNCHRONIZE}};
        // The structure ends in the first number of a list: room for 63.
        let mut list = [0usize; 64];
        // SAFETY: the job object is open and the list as large as said; the
        // count is held against its length.
        unsafe {
            if QueryInformationJobObject(self.job, JobObjectBasicProcessIdList, list.as_mut_ptr().cast(), size_of_val(&list) as u32, None).is_err() { return; }
            let count = (*list.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()).NumberOfProcessIdsInList as usize;
            for &id in &list[1..][..count.min(63)] {
                if self.seen.iter().any(|(known, _)| *known == id) { continue; }
                if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE, false, id as u32) { self.seen.push((id, process)); }
            }
        }
    }
    /// Ends what is left and waits until nothing is: memory of the graphics
    /// card is given back as a process ends, not before.
    fn finish(&mut self) {
        use windows::Win32::System::{JobObjects::TerminateJobObject, Threading::WaitForSingleObject};
        self.look();
        // SAFETY: the handles are open until Drop.
        unsafe {
            let _ = TerminateJobObject(self.job, 1);
            for (_, process) in &self.seen { WaitForSingleObject(*process, 10_000); }
        }
    }
}

#[cfg(all(windows, target_pointer_width = "64"))]
impl Drop for Group {
    // SAFETY: closes the handles that were opened, once each.
    fn drop(&mut self) {
        use windows::Win32::Foundation::CloseHandle;
        self.finish();
        unsafe {
            for (_, process) in &self.seen { let _ = CloseHandle(*process); }
            let _ = CloseHandle(self.job);
        }
    }
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
pub(crate) struct Group;
#[cfg(not(all(windows, target_pointer_width = "64")))]
impl Group {
    fn of(_: &Child) -> Option<Group> { None }
    pub(crate) fn of_process(_: u32) -> Option<Group> { None }
    pub(crate) fn look(&mut self) {}
}

/// Runs `cmd` with its output in `file` until it ends, and comes back only
/// when its process and all it started are gone. `heard` gets the output as
/// it arrives.
pub(crate) fn run(mut cmd: Command, file: &Path, cancel: &AtomicBool, limits: Limits, heard: &mut dyn FnMut(&[u8])) -> Result<(), Trouble> {
    let failed = |e: std::io::Error| Trouble::Failed(e.to_string());
    if cmd.get_args().any(|a| a == "--watch") { cmd.stdin(Stdio::piped()); } else { cmd.stdin(Stdio::null()); }
    if cancel.load(Ordering::Relaxed) { return Err(Trouble::Cancelled); }
    let exe = PathBuf::from(cmd.get_program());
    let folder = exe.parent().filter(|_| exe.is_absolute() && exe.is_file())
        .ok_or_else(|| Trouble::Failed("program missing".into()))?;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No window; below normal priority.
        cmd.creation_flags(0x0800_0000 | 0x4000);
    }
    // What the tool says goes to a small log (the last run only), so that a
    // failure can be told from a timeout afterwards. Without a log folder
    // the tool still runs.
    let log = log_path();
    let errors = log.parent().and_then(|dir| std::fs::create_dir_all(dir).ok()).and_then(|_| std::fs::File::create(&log).ok());
    let mut child = cmd.current_dir(folder)
        .stderr(errors.map_or_else(Stdio::null, Stdio::from))
        .stdout(std::fs::File::create(file).map_err(failed)?)
        .spawn().map_err(failed)?;
    let mut group = Group::of(&child);
    let start = Instant::now();
    let mut output = std::fs::File::open(file).ok();
    let mut block = [0u8; 4096];
    let mut silent = true;
    let mut listen = |silent: &mut bool| {
        // Not without end: a program that never stops writing must still
        // be cancelled in time.
        for _ in 0..8 {
            match output.as_mut().map(|o| o.read(&mut block)) {
                Some(Ok(n)) if n > 0 => { *silent = false; heard(&block[..n]); }
                _ => break,
            }
        }
    };
    let end = loop {
        listen(&mut silent);
        // What it starts in turn (the recogniser its server) is seen here.
        if let Some(group) = &mut group { group.look(); }
        if cancel.load(Ordering::Relaxed) { break Err(Trouble::Cancelled); }
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break Ok(()),
            Ok(Some(status)) => break Err(Trouble::Failed(format!("ended with {status}"))),
            Err(e) => break Err(failed(e)),
            Ok(None) => {}
        }
        if silent && limits.first.is_some_and(|most| start.elapsed() > most) { break Err(Trouble::Silent); }
        if start.elapsed() > limits.whole { break Err(Trouble::Slow); }
        std::thread::sleep(Duration::from_millis(40));
    };
    let _ = child.kill();
    let _ = child.wait();
    // Also waits for everything it started.
    drop(group);
    if end.is_ok() {
        // What came between the last look and the end.
        loop {
            let mut none = true;
            listen(&mut none);
            if none { break; }
        }
    }
    if let (Err(trouble), Ok(mut f)) = (&end, std::fs::OpenOptions::new().append(true).open(&log)) {
        let _ = writeln!(f, "\n[Sonatina] {trouble:?} after {:.1} s (limit {} s)", start.elapsed().as_secs_f32(), limits.whole.as_secs());
    }
    end
}

#[cfg(all(test, windows))]
pub(crate) mod tests {
    use super::*;

    /// A pretend program: Windows' own command line doing `what`.
    pub(crate) fn pretend(what: &str) -> Command {
        use std::os::windows::process::CommandExt;
        let shell = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32").join("cmd.exe");
        let mut cmd = Command::new(shell);
        cmd.arg("/d").arg("/c").raw_arg(what);
        cmd
    }
    /// Does nothing for a minute, in a second process that holds `file`.
    pub(crate) fn hang(file: &Path) -> String { format!("ping -n 60 127.0.0.1 > \"{}\"", file.display()) }
    /// Nobody holds `file` any more: whoever wrote it has ended.
    pub(crate) fn free(file: &Path) -> bool {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).share_mode(0).open(file).is_ok()
    }
    const LONG: Limits = Limits { first: None, whole: Duration::from_secs(30) };

    #[test]
    fn output_is_heard_to_the_last_byte_and_errors_are_told() {
        let dir = tempfile::tempdir().unwrap();
        let never = AtomicBool::new(false);
        let words = "窗外的雨\n".repeat(9000);
        std::fs::write(dir.path().join("words.txt"), &words).unwrap();
        let mut heard = Vec::new();
        let ran = run(pretend(&format!("type \"{}\"", dir.path().join("words.txt").display())), &dir.path().join("out"), &never, LONG, &mut |data| heard.extend_from_slice(data));
        assert_eq!((ran, heard == words.as_bytes()), (Ok(()), true), "{}", heard.len());
        assert!(matches!(run(pretend("exit 3"), &dir.path().join("out"), &never, LONG, &mut |_| {}), Err(Trouble::Failed(_))));
        for gone in [dir.path().join("nothing.exe"), PathBuf::from("cmd.exe")] {
            assert!(matches!(run(Command::new(gone), &dir.path().join("out"), &never, LONG, &mut |_| {}), Err(Trouble::Failed(_))));
        }
    }

    /// Silent, too slow, cancelled: each is over at once, and with it the
    /// program that was started by the program.
    #[test]
    fn nothing_is_left_of_a_program_that_was_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("held");
        let cancel = AtomicBool::new(false);
        let secs = Duration::from_secs_f32;
        let start = Instant::now();
        let silent = run(pretend(&hang(&held)), &dir.path().join("out"), &cancel, Limits { first: Some(secs(0.8)), ..LONG }, &mut |_| {});
        assert_eq!((silent, free(&held)), (Err(Trouble::Silent), true));
        // It says something, then hangs.
        let slow = run(pretend(&format!("echo la& {}", hang(&held))), &dir.path().join("out"), &cancel, Limits { first: Some(secs(0.8)), whole: secs(1.6) }, &mut |_| {});
        assert_eq!((slow, free(&held)), (Err(Trouble::Slow), true));
        std::thread::scope(|s| {
            s.spawn(|| { while !held.exists() || free(&held) { std::thread::sleep(secs(0.02)); } cancel.store(true, Ordering::Relaxed); });
            let asked = run(pretend(&hang(&held)), &dir.path().join("out"), &cancel, LONG, &mut |_| {});
            assert_eq!((asked, free(&held)), (Err(Trouble::Cancelled), true));
        });
        // Cancelled before it began: not started.
        std::fs::remove_file(&held).unwrap();
        assert_eq!(run(pretend(&hang(&held)), &dir.path().join("out"), &cancel, LONG, &mut |_| {}), Err(Trouble::Cancelled));
        assert!(!held.exists() && start.elapsed() < secs(15.0));
    }

    /// Sonatina ended from outside while a program runs (also a crash, or
    /// the window closed): Windows ends the program with it.
    #[test]
    fn a_program_does_not_outlive_sonatina() {
        let dir = tempfile::tempdir().unwrap();
        let held = dir.path().join("held");
        let mut sonatina = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "lyric_run::tests::sonatina_that_is_ended", "--ignored"]).env("SONATINA_TEST_HELD", &held)
            .stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while (!held.exists() || free(&held)) && Instant::now() < until { std::thread::sleep(Duration::from_millis(20)); }
        assert!(held.exists() && !free(&held));
        sonatina.kill().unwrap();
        sonatina.wait().unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while !free(&held) && Instant::now() < until { std::thread::sleep(Duration::from_millis(20)); }
        assert!(free(&held));
    }

    #[test]
    #[ignore = "started by the test above"]
    fn sonatina_that_is_ended() {
        let Some(held) = std::env::var_os("SONATINA_TEST_HELD").map(PathBuf::from) else { return };
        let _ = run(pretend(&hang(&held)), &held.with_file_name("out"), &AtomicBool::new(false), LONG, &mut |_| {});
    }
}
