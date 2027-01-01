//! A copy of Perchbar that waits while an update is installed, and starts
//! Perchbar when nothing else did. It writes nothing: not the data folder, not
//! the log, not the registry.

use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use windows::core::{w, Owned, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_NO_MORE_FILES, FILETIME, HANDLE, WAIT_TIMEOUT,
};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenMutexW, OpenProcess, WaitForSingleObject,
    CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    SYNCHRONIZATION_SYNCHRONIZE,
};

/// The first argument of a helper. After it come the process id of the old
/// Perchbar and the installed exe.
pub const FLAG: &str = "--restart-helper";
/// Exists while a Perchbar runs in this session.
pub const MUTEX: PCWSTR = w!("Local\\Perchbar");

/// Each install makes a folder in the temp folder with this and random letters
/// and digits as its name, and nothing but [`COPY`] in it.
pub const FOLDER_PREFIX: &str = "perchbar-restart-";
/// The helper's exe. Not called perchbar.exe, because the installer closes
/// that.
pub const COPY: &str = "perchbar-restart.exe";

/// The only program a helper starts.
const EXE: &str = "perchbar.exe";
/// How long the installer gets to start Perchbar after it ended.
pub const QUIET_SECS: u64 = 10;
/// A Perchbar that is there this long stays. One that the user starts by hand
/// can be a second one that ends at once.
const ALONE_SECS: u64 = 3;
pub const LIMIT_SECS: u64 = 5 * 60;
/// How long starting Perchbar is tried at least.
const LEAST_TRY_SECS: u64 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Wait,
    Done,
    StartPerchbar,
}

/// `alone_secs`: how long a Perchbar has run while the old one and the
/// installer were gone. `quiet_secs`: how long those two have been gone.
pub fn step(
    perchbar_running: bool,
    old_or_installer_alive: bool,
    alone_secs: u64,
    quiet_secs: u64,
    elapsed_secs: u64,
) -> Step {
    let over = elapsed_secs >= LIMIT_SECS;
    match (perchbar_running, old_or_installer_alive) {
        (true, false) if alone_secs >= ALONE_SECS => Step::Done,
        // An old Perchbar that never ended. A second one would not start.
        (true, true) if over => Step::Done,
        _ if over => Step::StartPerchbar,
        (false, false) if quiet_secs >= QUIET_SECS => Step::StartPerchbar,
        _ => Step::Wait,
    }
}

/// Copies `exe`, this Perchbar, to a new folder in `temp`. Windows looks for
/// DLLs next to an exe, so the copy must not lie among files of others.
pub fn prepare(exe: &Path, temp: &Path) -> io::Result<PathBuf> {
    if !is_perchbar(exe) {
        let message = format!("{} is not {EXE}", exe.display());
        return Err(io::Error::new(io::ErrorKind::InvalidInput, message));
    }
    let folder = tempfile::Builder::new()
        .prefix(FOLDER_PREFIX)
        .tempdir_in(temp)?;
    let copy = copy_into(folder.path(), exe)?;
    // The helper runs from it.
    let _ = folder.keep();
    Ok(copy)
}

fn copy_into(folder: &Path, exe: &Path) -> io::Result<PathBuf> {
    let copy = folder.join(COPY);
    io::copy(&mut File::open(exe)?, &mut File::create_new(&copy)?)?;
    Ok(copy)
}

/// Deletes what [`prepare`] made.
pub fn discard(copy: &Path) {
    let _ = std::fs::remove_file(copy);
    if let Some(folder) = copy.parent() {
        // Fails when anything else is in it.
        let _ = std::fs::remove_dir(folder);
    }
}

/// Starts `copy` as the helper that brings `exe` back.
pub fn launch(copy: &Path, exe: &Path) -> io::Result<Child> {
    // Not the folder of Perchbar, which the helper would keep in use, and not
    // one where others can put a DLL.
    quiet_command(copy, &system_folder()?)
        .arg(FLAG)
        .arg(std::process::id().to_string())
        .arg(exe)
        .spawn()
}

fn system_folder() -> io::Result<PathBuf> {
    let mut path = [0u16; 260];
    // SAFETY: writes at most the length of `path`.
    let len = unsafe { GetSystemDirectoryW(Some(&mut path)) } as usize;
    match path.get(..len) {
        Some(path) if len > 0 => Ok(OsString::from_wide(path).into()),
        _ => Err(io::Error::last_os_error()),
    }
}

fn quiet_command(exe: &Path, folder: &Path) -> Command {
    let mut command = Command::new(exe);
    command
        .current_dir(folder)
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

/// All a helper does. `args` are those after [`FLAG`].
pub fn main(args: impl IntoIterator<Item = OsString>) {
    if let Some((old_pid, exe)) = parse(args) {
        run(old_pid, &exe, MUTEX, Duration::from_secs(1), start);
    }
}

fn parse(args: impl IntoIterator<Item = OsString>) -> Option<(u32, PathBuf)> {
    let mut args = args.into_iter();
    let old_pid = args.next()?.to_str()?.parse().ok()?;
    let exe = args.next()?.into();
    args.next().is_none().then_some((old_pid, exe))
}

/// Waits for a new Perchbar and starts one with `start` if none comes. One
/// `poll` counts as a second. The clock would also count the time the PC
/// sleeps, in which the installer does nothing either.
fn run(
    old_pid: u32,
    exe: &Path,
    mutex: PCWSTR,
    poll: Duration,
    mut start: impl FnMut(&Path) -> io::Result<()>,
) {
    if !may_start(exe) {
        return;
    }
    let (step, elapsed) = watch(old_pid, mutex, poll);
    if step != Step::StartPerchbar {
        return;
    }
    // The exe can be missing or in use for a while.
    let mut alone = 0;
    for _ in 0..tries(elapsed) {
        if exists(mutex) {
            alone += 1;
            if alone >= ALONE_SECS {
                return;
            }
        } else {
            alone = 0;
            if start(exe).is_ok() {
                return;
            }
        }
        std::thread::sleep(poll);
    }
}

fn tries(elapsed_secs: u64) -> u64 {
    LIMIT_SECS.saturating_sub(elapsed_secs).max(LEAST_TRY_SECS)
}

fn is_perchbar(exe: &Path) -> bool {
    may_start(exe) && exe.is_file()
}

fn may_start(exe: &Path) -> bool {
    exe.is_absolute()
        && exe
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(EXE))
}

/// Starts Perchbar in its own folder, as its shortcut does.
fn start(exe: &Path) -> io::Result<()> {
    let folder = exe.parent().ok_or(io::ErrorKind::NotFound)?;
    quiet_command(exe, folder).spawn().map(drop)
}

/// Returns what to do and how long it took to know.
fn watch(old_pid: u32, mutex: PCWSTR, poll: Duration) -> (Step, u64) {
    // SAFETY: a constant pseudo handle.
    let since = started_at(unsafe { GetCurrentProcess() }).unwrap_or(0);
    // While this handle is open, Windows gives the id to no other process.
    let old = open_old(old_pid, since);
    let closed_off = closed_off_children(old_pid);
    let (mut elapsed, mut alone, mut quiet) = (0, 0, 0);
    loop {
        // In this order: the old Perchbar starts the installer before it ends,
        // and only when it is gone is the mutex that of a new one.
        let alive =
            old.as_ref().is_some_and(|p| runs(**p)) || installer_runs(old_pid, since, &closed_off);
        let running = exists(mutex);
        alone = if running && !alive { alone + 1 } else { 0 };
        let step = step(running, alive, alone, quiet, elapsed);
        if step != Step::Wait {
            return (step, elapsed);
        }
        std::thread::sleep(poll);
        elapsed += 1;
        quiet = if alive { 0 } else { quiet + 1 };
    }
}

/// The process `pid`, unless it started after `since`: then the old Perchbar is
/// gone and its id was given away.
fn open_old(pid: u32, since: u64) -> Option<Owned<HANDLE>> {
    open(pid)
        .ok()
        .filter(|p| started_at(**p).is_none_or(|at| at <= since))
}

fn open(pid: u32) -> windows::core::Result<Owned<HANDLE>> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
    // SAFETY: the new handle has one owner.
    unsafe { OpenProcess(access, false, pid).map(|h| Owned::new(h)) }
}

fn runs(process: HANDLE) -> bool {
    // SAFETY: the caller keeps the handle open.
    unsafe { WaitForSingleObject(process, 0) == WAIT_TIMEOUT }
}

/// When `process` started, in units of 100 ns.
fn started_at(process: HANDLE) -> Option<u64> {
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: four valid FILETIMEs, and the caller keeps the handle open.
    unsafe { GetProcessTimes(process, created, exited, kernel, user) }.ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Whether a process runs that the old Perchbar started after this helper.
/// Those it started earlier, such as WebView2, are not the installer. When
/// Windows does not say, it does, unless the process is in `closed_off`:
/// waiting ends anyway.
fn installer_runs(old_pid: u32, since: u64, closed_off: &[u32]) -> bool {
    let Ok(children) = children(old_pid) else {
        return true;
    };
    children
        .into_iter()
        .map(|p| p.th32ProcessID)
        .filter(|&pid| pid != std::process::id())
        .any(|pid| match open(pid) {
            Ok(p) => runs(*p) && started_at(*p).is_none_or(|at| at > since),
            // Otherwise it ended after the list was made.
            Err(e) => e.code() == code(ERROR_ACCESS_DENIED) && !closed_off.contains(&pid),
        })
}

/// The children of the old Perchbar that this helper may not open, so that it
/// cannot see when they started. Those that are there when the helper starts
/// are not the installer, which runs as the same user. They can even be
/// processes of Windows whose own parent had the same id long ago.
fn closed_off_children(old_pid: u32) -> Vec<u32> {
    let denied = |pid: &u32| open(*pid).is_err_and(|e| e.code() == code(ERROR_ACCESS_DENIED));
    let children = children(old_pid).unwrap_or_default().into_iter();
    children.map(|p| p.th32ProcessID).filter(denied).collect()
}

fn children(parent: u32) -> windows::core::Result<Vec<PROCESSENTRY32W>> {
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut found = Vec::new();
    // SAFETY: `entry` is valid with its size filled in, and the snapshot is
    // closed when it goes out of scope.
    unsafe {
        let snapshot = Owned::new(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut next = Process32FirstW(*snapshot, &mut entry);
        while next.is_ok() {
            if entry.th32ParentProcessID == parent {
                found.push(entry);
            }
            next = Process32NextW(*snapshot, &mut entry);
        }
        match next {
            Err(e) if e.code() != code(ERROR_NO_MORE_FILES) => Err(e),
            _ => Ok(found),
        }
    }
}

fn exists(mutex: PCWSTR) -> bool {
    // SAFETY: a NUL-terminated name; the new handle has one owner.
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, mutex).map(|h| Owned::new(h)) } {
        Ok(_) => true,
        // One that runs as administrator.
        Err(e) => e.code() == code(ERROR_ACCESS_DENIED),
    }
}

fn code(error: windows::Win32::Foundation::WIN32_ERROR) -> HRESULT {
    error.to_hresult()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::time::Instant;
    use windows::core::HSTRING;
    use windows::Win32::Security::{
        AdjustTokenPrivileges, ImpersonateSelf, InitializeSecurityDescriptor, RevertToSelf,
        SecurityImpersonation, SetKernelObjectSecurity, SetSecurityDescriptorDacl, ACL,
        ACL_REVISION, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_DESCRIPTOR,
        TOKEN_ADJUST_PRIVILEGES,
    };
    use windows::Win32::System::Threading::{
        CreateMutexW, GetCurrentThread, OpenThreadToken, TerminateProcess, PROCESS_TERMINATE,
        PROCESS_WRITE_DAC,
    };

    #[test]
    fn helper_steps() {
        assert_eq!(step(false, true, 0, 0, 5), Step::Wait); // installer busy
        assert_eq!(step(true, false, 3, 3, 20), Step::Done); // it came back
        assert_eq!(step(false, false, 0, 9, 20), Step::Wait); // give the installer time to start it
        assert_eq!(step(false, false, 0, 10, 20), Step::StartPerchbar);
        assert_eq!(step(false, true, 0, 0, 300), Step::StartPerchbar); // 5 minutes are over
        assert_eq!(step(true, true, 0, 0, 5), Step::Wait); // still the old Perchbar
    }

    #[test]
    fn a_perchbar_that_never_ended_is_not_started_twice() {
        assert_eq!(step(true, true, 0, 0, 299), Step::Wait);
        assert_eq!(step(true, true, 0, 0, 300), Step::Done);
    }

    #[test]
    fn a_perchbar_has_to_stay_before_the_helper_goes() {
        assert_eq!(step(true, false, 1, 1, 20), Step::Wait);
        assert_eq!(step(true, false, 2, 12, 20), Step::Wait);
        assert_eq!(step(true, false, 3, 12, 20), Step::Done);
        // Starting it looks at the mutex as well.
        assert_eq!(step(true, false, 2, 2, 300), Step::StartPerchbar);
    }

    #[test]
    fn starting_gets_the_rest_of_the_time_and_at_least_half_a_minute() {
        assert_eq!(tries(20), 280);
        assert_eq!(tries(270), 30);
        assert_eq!(tries(300), 30);
    }

    /// A small program that ends at once, under the name `name`.
    fn small_exe(dir: &Path, name: &str) -> PathBuf {
        let exe = dir.join(name);
        std::fs::copy(system32("hostname.exe"), &exe).unwrap();
        exe
    }

    fn system32(name: &str) -> PathBuf {
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join(name)
    }

    #[test]
    fn only_an_existing_perchbar_is_started() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!is_perchbar(&dir.path().join("perchbar.exe")), "missing");
        assert!(is_perchbar(&small_exe(dir.path(), "perchbar.exe")));
        assert!(is_perchbar(&dir.path().join("Perchbar.exe")));
        for other in ["other.exe", "perchbar.exe.exe", "perchbar"] {
            assert!(!is_perchbar(&small_exe(dir.path(), other)), "{other}");
        }
        for relative in ["perchbar.exe", r"C:perchbar.exe", r"\perchbar.exe", ""] {
            assert!(!is_perchbar(Path::new(relative)), "{relative}");
        }
        let folder = tempfile::tempdir().unwrap();
        std::fs::create_dir(folder.path().join("perchbar.exe")).unwrap();
        assert!(!is_perchbar(&folder.path().join("perchbar.exe")));
    }

    #[test]
    fn arguments_are_all_or_nothing() {
        let parse = |args: &[&str]| parse(args.iter().map(OsString::from));
        let exe = r"C:\Some folder\perchbar.exe";
        assert_eq!(parse(&["123", exe]), Some((123, exe.into())));
        for bad in [
            &[][..],
            &["123"],
            &["x", exe],
            &["-1", exe],
            &["1", exe, "x"],
        ] {
            assert_eq!(parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn each_install_has_a_folder_of_its_own() {
        let installed = tempfile::tempdir().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let exe = small_exe(installed.path(), "perchbar.exe");
        let first = prepare(&exe, temp.path()).unwrap();
        let second = prepare(&exe, temp.path()).unwrap();
        assert_ne!(first.parent(), second.parent());
        for copy in [&first, &second] {
            let folder = copy.parent().unwrap();
            assert_eq!(folder.parent(), Some(temp.path()));
            let name = folder.file_name().unwrap().to_str().unwrap();
            assert!(name.starts_with("perchbar-restart-"), "{name}");
            assert_eq!(copy.file_name().unwrap(), "perchbar-restart.exe");
            assert_eq!(std::fs::read_dir(folder).unwrap().count(), 1);
            assert_eq!(std::fs::read(copy).unwrap(), std::fs::read(&exe).unwrap());
        }
        discard(&first);
        assert!(!first.parent().unwrap().exists());
        assert!(second.exists());
    }

    #[test]
    fn an_existing_file_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let exe = small_exe(dir.path(), "perchbar.exe");
        let there = dir.path().join(COPY);
        std::fs::write(&there, "mine").unwrap();
        assert!(copy_into(dir.path(), &exe).is_err());
        assert_eq!(std::fs::read(&there).unwrap(), b"mine");
    }

    #[test]
    fn the_system_folder_comes_from_windows() {
        assert!(system_folder().unwrap().join("kernel32.dll").is_file());
    }

    #[test]
    fn nothing_is_prepared_for_an_exe_the_helper_would_refuse() {
        let dir = tempfile::tempdir().unwrap();
        let exe = small_exe(dir.path(), "renamed.exe");
        assert!(prepare(&exe, dir.path()).is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_helper_that_cannot_start_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let exe = small_exe(dir.path(), "perchbar.exe");
        assert!(launch(&dir.path().join("gone.exe"), &exe).is_err());
        // A harmless stand-in for the copy, which ignores what it is told.
        let mut child = launch(&small_exe(dir.path(), "copy.exe"), &exe).unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_later_process_with_the_same_id_is_not_the_old_one() {
        // SAFETY: a constant pseudo handle.
        let me = started_at(unsafe { GetCurrentProcess() }).unwrap();
        assert!(open_old(std::process::id(), me + 1).is_some());
        assert!(open_old(std::process::id(), me - 1).is_none());
    }

    /// Ends at once and leaves a child that runs for about 2 seconds, like
    /// Perchbar and its installer.
    fn old_perchbar() -> Child {
        Command::new(system32("cmd.exe"))
            .args([
                "/d",
                "/c",
                "start",
                "/b",
                "ping.exe",
                "-n",
                "3",
                "127.0.0.1",
            ])
            .current_dir(system32(""))
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[test]
    fn perchbar_is_started_when_the_installer_did_not() {
        let begin = Instant::now();
        let mut old = old_perchbar();
        let (end, _) = watch(old.id(), text(&mutex("none")), POLL);
        assert_eq!(end, Step::StartPerchbar);
        let took = begin.elapsed();
        assert!(took > Duration::from_millis(1500), "too early: {took:?}");
        old.wait().unwrap();
    }

    const POLL: Duration = Duration::from_millis(20);

    /// A process that ended, and left nothing behind. No other process gets its
    /// id while this is held.
    fn gone() -> Child {
        let mut child = Command::new(system32("hostname.exe"))
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        child.wait().unwrap();
        // Its conhost.exe ends a moment later, and would count as the installer.
        // SAFETY: a constant pseudo handle.
        let since = started_at(unsafe { GetCurrentProcess() }).unwrap();
        let closed_off = closed_off_children(child.id());
        let ended = soon(|| !installer_runs(child.id(), since, &closed_off));
        assert!(ended, "left behind: {}", describe(child.id()));
        child
    }

    #[test]
    fn an_exe_in_use_is_tried_again() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let exe = small_exe(dir.path(), "perchbar.exe");
        let mut busy = Some(File::options().read(true).share_mode(0).open(&exe).unwrap());
        let mut results = Vec::new();
        run(gone().id(), &exe, text(&mutex("busy")), POLL, |exe| {
            let result = start(exe);
            results.push(result.is_ok());
            if results.len() == 2 {
                busy = None;
            }
            result
        });
        assert_eq!(results, [false, false, true]);
    }

    #[test]
    fn a_missing_exe_is_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("perchbar.exe");
        let mut results = Vec::new();
        run(gone().id(), &exe, text(&mutex("missing")), POLL, |exe| {
            let result = start(exe);
            results.push(result.is_ok());
            if results.len() == 2 {
                small_exe(dir.path(), "perchbar.exe");
            }
            result
        });
        assert_eq!(results, [false, false, true]);
    }

    #[test]
    fn a_perchbar_that_comes_during_the_tries_ends_them() {
        let dir = tempfile::tempdir().unwrap();
        let exe = small_exe(dir.path(), "perchbar.exe");
        let name = mutex("late");
        let name = text(&name);
        let (mut tries, mut running) = (0, None);
        run(gone().id(), &exe, name, POLL, |_| {
            tries += 1;
            if tries == 3 {
                running = Some(hold(name));
            }
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!(tries, 3);
        drop(running);
    }

    #[test]
    fn a_perchbar_is_watched_for_three_polls() {
        let name = mutex("three");
        let name = text(&name);
        let _running = hold(name);
        assert_eq!(watch(gone().id(), name, POLL), (Step::Done, 2));
    }

    #[test]
    fn another_program_is_never_started() {
        let dir = tempfile::tempdir().unwrap();
        let exe = small_exe(dir.path(), "other.exe");
        run(gone().id(), &exe, text(&mutex("other")), POLL, |_| {
            panic!("started")
        });
    }

    #[test]
    fn only_a_child_that_started_later_is_the_installer() {
        // Runs until its input ends. On a busy PC one look at the processes can
        // take seconds, so a child that ends by itself could be missed.
        let mut old = Command::new(system32("cmd.exe"))
            .args(["/d", "/c", "findstr.exe", "x"])
            .current_dir(system32(""))
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        // Older processes can carry the id of `old` as that of their parent.
        let since = started_at(HANDLE(old.as_raw_handle())).unwrap();
        let closed_off = closed_off_children(old.id());
        assert!(soon(|| installer_runs(old.id(), since, &closed_off)));
        // As for WebView2, which Perchbar started before the helper. A child that
        // cannot be opened yet counts for a moment.
        assert!(soon(|| !installer_runs(old.id(), u64::MAX, &closed_off)));
        // Also closes its input.
        old.wait().unwrap();
        // Without a console to share, cmd.exe has a conhost.exe that ends a
        // moment later.
        let ended = soon(|| !installer_runs(old.id(), since, &closed_off));
        assert!(ended, "seen as the installer: {}", describe(old.id()));
    }

    fn describe(parent: u32) -> String {
        let children = children(parent).unwrap();
        let lines = children.iter().map(|p| {
            let state = open(p.th32ProcessID).map(|h| (runs(*h), started_at(*h)));
            let (name, pid) = (name(p), p.th32ProcessID);
            format!("{name} {pid}, (runs, started): {state:?}")
        });
        lines.collect::<Vec<_>>().join("; ")
    }

    /// This thread without the privileges of its user. In CI that user is an
    /// administrator with the debug privilege, which opens any process.
    struct Unprivileged;

    impl Unprivileged {
        fn new() -> Unprivileged {
            // SAFETY: the token goes to a valid place and has one owner.
            unsafe {
                ImpersonateSelf(SecurityImpersonation).unwrap();
                let this = Unprivileged;
                let mut token = Owned::new(HANDLE::default());
                OpenThreadToken(
                    GetCurrentThread(),
                    TOKEN_ADJUST_PRIVILEGES,
                    true,
                    &mut *token,
                )
                .unwrap();
                AdjustTokenPrivileges(*token, true, None, 0, None, None).unwrap();
                this
            }
        }
    }

    impl Drop for Unprivileged {
        fn drop(&mut self) {
            // SAFETY: only ends what `new` began.
            unsafe { RevertToSelf().unwrap() };
        }
    }

    /// Takes away all access to `process`, as Windows does for its own.
    fn close_off(process: HANDLE) {
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let descriptor = PSECURITY_DESCRIPTOR(&raw mut descriptor as _);
        let nobody = ACL {
            AclRevision: ACL_REVISION.0 as u8,
            AclSize: std::mem::size_of::<ACL>() as u16,
            ..Default::default()
        };
        // SAFETY: both structs outlive the calls, and the caller keeps the
        // handle open.
        unsafe {
            InitializeSecurityDescriptor(descriptor, 1).unwrap();
            SetSecurityDescriptorDacl(descriptor, true, Some(&nobody), false).unwrap();
            SetKernelObjectSecurity(process, DACL_SECURITY_INFORMATION, descriptor).unwrap();
        }
    }

    /// Windows gives ids out again. A process of Windows itself, whose parent
    /// ended long ago, can seem to be a child of the old Perchbar.
    #[test]
    fn a_closed_off_process_from_before_the_helper_is_not_the_installer() {
        // The console without a window has a conhost.exe for as long as ping.exe
        // runs. The outer cmd.exe is its parent, so `old` has only ping.exe.
        let mut outer = Command::new(system32("cmd.exe"))
            .args(["/d", "/c", "cmd.exe", "/d", "/c"])
            .args(["ping.exe", "-n", "60", "127.0.0.1"])
            .current_dir(system32(""))
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Closed off before it is ready, ping.exe could fail to start.
        let mut output = outer.stdout.take().unwrap();
        output.read_exact(&mut [0]).unwrap();
        let child_of = |parent, exe| {
            let children = children(parent).unwrap().into_iter();
            let mut found = children.filter(|p| name(p).eq_ignore_ascii_case(exe));
            found.next().unwrap().th32ProcessID
        };
        let old_pid = child_of(outer.id(), "cmd.exe");
        let pid = child_of(old_pid, "ping.exe");
        // SAFETY: the new handles have one owner.
        let (old, child) = unsafe {
            let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
            let old = Owned::new(OpenProcess(access, false, old_pid).unwrap());
            let access = PROCESS_TERMINATE | PROCESS_WRITE_DAC;
            (old, Owned::new(OpenProcess(access, false, pid).unwrap()))
        };
        close_off(*child);
        let _unprivileged = Unprivileged::new();
        let refused = open(pid).err().map(|e| e.code());
        let as_new = installer_runs(old_pid, u64::MAX, &[]);
        // SAFETY: the handle is open and may end the process.
        unsafe { TerminateProcess(*old, 0).unwrap() };
        outer.wait().unwrap();
        let (end, elapsed) = watch(old_pid, text(&mutex("closed")), POLL);
        // SAFETY: the handle is open and may end the process.
        unsafe { TerminateProcess(*child, 0).unwrap() };
        assert_eq!(refused, Some(code(ERROR_ACCESS_DENIED)));
        assert!(as_new, "one that comes later can be the installer");
        assert_eq!(end, Step::StartPerchbar);
        // Not only because the time is over.
        assert!(elapsed < LIMIT_SECS / 2, "{elapsed}");
    }

    /// Whether `met` becomes true within half a minute.
    fn soon(mut met: impl FnMut() -> bool) -> bool {
        let begin = Instant::now();
        while !met() {
            if begin.elapsed() > Duration::from_secs(30) {
                return false;
            }
            std::thread::sleep(POLL);
        }
        true
    }

    fn name(process: &PROCESSENTRY32W) -> String {
        let name = process.szExeFile.iter().take_while(|c| **c != 0);
        String::from_utf16_lossy(&name.copied().collect::<Vec<_>>())
    }

    /// A name for one test in this run. Other runs of the tests on this PC see
    /// the same mutexes.
    fn mutex(test: &str) -> HSTRING {
        format!("Local\\Perchbar-test-{test}-{}", std::process::id()).into()
    }

    /// Valid as long as `name` is.
    fn text(name: &HSTRING) -> PCWSTR {
        PCWSTR(name.as_ptr())
    }

    fn hold(mutex: PCWSTR) -> Owned<HANDLE> {
        // SAFETY: the callers keep the name; the new handle has one owner.
        unsafe { Owned::new(CreateMutexW(None, false, mutex).unwrap()) }
    }

    #[test]
    fn a_new_perchbar_ends_the_helper() {
        let name = mutex("running");
        let name = text(&name);
        let _running = hold(name);
        let mut old = old_perchbar();
        let (end, _) = watch(old.id(), name, POLL);
        assert_eq!(end, Step::Done);
        old.wait().unwrap();
    }
}
