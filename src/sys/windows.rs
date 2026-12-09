//! Windows platform calls: `ConPTY`, console modes, job objects, the process table, time zone.
//! Every `unsafe` block here has a `// SAFETY:` comment.

use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::iter::{once, repeat_n};
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::ptr::{null, null_mut, read_unaligned};
use std::sync::{mpsc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows_sys::core::BOOL;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    GetLastError, LocalFree, ERROR_ACCESS_DENIED, FALSE, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    SYSTEMTIME, TRUE, UNICODE_STRING, WAIT_FAILED,
};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
};
use windows_sys::Win32::System::Console::{
    ClosePseudoConsole, CreatePseudoConsole, GetConsoleCP, GetConsoleMode, GetConsoleOutputCP,
    GetConsoleScreenBufferInfo, ResizePseudoConsole, SetConsoleCP, SetConsoleCtrlHandler,
    SetConsoleMode, SetConsoleOutputCP, CONSOLE_SCREEN_BUFFER_INFO, COORD, CTRL_BREAK_EVENT,
    CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT, DISABLE_NEWLINE_AUTO_RETURN,
    ENABLE_ECHO_INPUT, ENABLE_LINE_INPUT, ENABLE_PROCESSED_INPUT, ENABLE_VIRTUAL_TERMINAL_INPUT,
    ENABLE_VIRTUAL_TERMINAL_PROCESSING, HPCON,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, DeleteProcThreadAttributeList, GetExitCodeProcess, GetProcessTimes,
    InitializeProcThreadAttributeList, OpenProcess, QueryFullProcessImageNameW, ResumeThread,
    TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, INFINITE,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION, PROCESS_QUERY_INFORMATION,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE,
    STARTUPINFOEXW, STARTUPINFOW,
};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows_sys::Win32::UI::Shell::CommandLineToArgvW;

use super::{Winsize, SIGHUP, SIGTERM, SIGWINCH};

/// `STILL_ACTIVE`: the exit code `GetExitCodeProcess` reports while a process runs.
const STILL_ACTIVE_CODE: u32 = 259;
/// The console size is looked at this often, for SIGWINCH.
const RESIZE_POLL: Duration = Duration::from_millis(250);
/// 100-ns ticks from 1601-01-01 (FILETIME's epoch) to 1970-01-01 (Unix's).
const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
/// The UTF-8 code page.
const CP_UTF8: u32 = 65001;

fn hresult_error(what: &str, hr: i32) -> io::Error {
    io::Error::other(format!("{what} failed: {hr:#010x}"))
}

/// `s` as UTF-16 with a terminating NUL, for the `W` APIs.
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(once(0)).collect()
}

fn console_mode(h: BorrowedHandle<'_>) -> io::Result<u32> {
    let mut mode = 0;
    // SAFETY: GetConsoleMode writes one u32 through the pointer, which points at a live local;
    // the handle is borrowed, so it stays open for the call.
    if unsafe { GetConsoleMode(h.as_raw_handle(), &raw mut mode) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(mode)
}

fn set_console_mode(h: BorrowedHandle<'_>, mode: u32) -> io::Result<()> {
    // SAFETY: SetConsoleMode takes the mode by value; the handle is borrowed for the call.
    if unsafe { SetConsoleMode(h.as_raw_handle(), mode) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn set_utf8_code_pages() -> io::Result<()> {
    // SAFETY: SetConsoleCP takes a code page number by value and touches no memory of ours.
    let input = unsafe { SetConsoleCP(CP_UTF8) };
    // SAFETY: SetConsoleOutputCP takes a code page number by value and touches no memory of ours.
    let output = unsafe { SetConsoleOutputCP(CP_UTF8) };
    if input == FALSE || output == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The console modes and code pages before raw mode, with the handles to put them back on.
#[derive(Debug)]
pub(crate) struct Saved {
    input: OwnedHandle,
    output: OwnedHandle,
    in_mode: u32,
    out_mode: u32,
    in_cp: u32,
    out_cp: u32,
}

/// Sets the console on `input` and stdout for a pod: keys arrive as the bytes the terminal
/// sends (VT input, no line editing, no echo, no Ctrl+C signal), and output is VT with UTF-8.
/// Undoes its changes on any failure.
pub(crate) fn enter_raw(input: BorrowedHandle<'_>) -> io::Result<Saved> {
    let stdout = io::stdout();
    let output = stdout.as_handle();
    let in_mode = console_mode(input)?;
    let out_mode = console_mode(output)?;
    // SAFETY: GetConsoleCP takes no arguments and touches no memory of ours.
    let in_cp = unsafe { GetConsoleCP() };
    // SAFETY: GetConsoleOutputCP takes no arguments and touches no memory of ours.
    let out_cp = unsafe { GetConsoleOutputCP() };
    let saved = Saved {
        input: input.try_clone_to_owned()?,
        output: output.try_clone_to_owned()?,
        in_mode,
        out_mode,
        in_cp,
        out_cp,
    };
    let raw_in = (in_mode & !(ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT | ENABLE_PROCESSED_INPUT))
        | ENABLE_VIRTUAL_TERMINAL_INPUT;
    let raw_out = out_mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING | DISABLE_NEWLINE_AUTO_RETURN;
    let done = set_console_mode(input, raw_in)
        .and_then(|()| set_console_mode(output, raw_out))
        .and_then(|()| set_utf8_code_pages());
    match done {
        Ok(()) => Ok(saved),
        Err(e) => {
            restore(&saved);
            Err(e)
        }
    }
}

/// Puts back the console modes and code pages [`enter_raw`] saved.
pub(crate) fn restore(s: &Saved) {
    let _ = set_console_mode(s.input.as_handle(), s.in_mode);
    let _ = set_console_mode(s.output.as_handle(), s.out_mode);
    // SAFETY: SetConsoleCP takes a code page number by value and touches no memory of ours.
    unsafe { SetConsoleCP(s.in_cp) };
    // SAFETY: SetConsoleOutputCP takes a code page number by value and touches no memory of ours.
    unsafe { SetConsoleOutputCP(s.out_cp) };
}

/// Windows has no `O_NONBLOCK`: console handles are always blocking.
#[expect(
    clippy::unnecessary_wraps,
    reason = "same signature as the Unix version, which can fail"
)]
pub(crate) fn clear_nonblocking(_fd: impl Sized) -> io::Result<()> {
    Ok(())
}

/// The size of the console window (stdout's screen buffer window), whatever `_fd` is.
pub(crate) fn winsize(_fd: impl Sized) -> io::Result<Winsize> {
    let stdout = io::stdout();
    let mut info: CONSOLE_SCREEN_BUFFER_INFO =
        // SAFETY: every field of CONSOLE_SCREEN_BUFFER_INFO is an integer, so all zeros is a
        // valid value; GetConsoleScreenBufferInfo overwrites it on success.
        unsafe { zeroed() };
    // SAFETY: GetConsoleScreenBufferInfo writes one CONSOLE_SCREEN_BUFFER_INFO through the
    // pointer, which points at a live local; the handle is borrowed for the call.
    if unsafe { GetConsoleScreenBufferInfo(stdout.as_handle().as_raw_handle(), &raw mut info) }
        == FALSE
    {
        return Err(io::Error::last_os_error());
    }
    let w = info.srWindow;
    let cols = i32::from(w.Right) - i32::from(w.Left) + 1;
    let rows = i32::from(w.Bottom) - i32::from(w.Top) + 1;
    Ok(Winsize {
        rows: u16::try_from(rows).map_err(io::Error::other)?,
        cols: u16::try_from(cols).map_err(io::Error::other)?,
        xpixel: 0,
        ypixel: 0,
    })
}

/// Windows has no malloc to ask for its free pages back: nothing to do.
pub(crate) fn release_free_memory() {}

/// Fills `buf` from the system's preferred random generator (`BCryptGenRandom`).
pub(crate) fn random_bytes(buf: &mut [u8]) -> io::Result<()> {
    let len = u32::try_from(buf.len()).map_err(io::Error::other)?;
    // SAFETY: the call writes `len` bytes into buf, which is live and that long; with no
    // algorithm handle and the system-preferred flag, the default generator is used.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            buf.as_mut_ptr(),
            len,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed: {status:#010x}"
        )));
    }
    Ok(())
}

fn filetime(t: u64) -> FILETIME {
    FILETIME {
        dwLowDateTime: u32::try_from(t & 0xFFFF_FFFF).unwrap_or(0),
        dwHighDateTime: u32::try_from(t >> 32).unwrap_or(0),
    }
}

fn filetime_ticks(ft: FILETIME) -> u64 {
    u64::from(ft.dwHighDateTime) << 32 | u64::from(ft.dwLowDateTime)
}

/// The local time zone's offset from UTC at `unix` seconds, DST included: the zone's rules say
/// what local time the instant has, and the difference from UTC is the offset.
pub(crate) fn utc_offset(unix: i64) -> io::Result<i32> {
    let since_1601 = unix
        .checked_add(11_644_473_600)
        .ok_or_else(|| io::Error::other("time out of range"))?;
    let ticks = u64::try_from(since_1601)
        .ok()
        .and_then(|s| s.checked_mul(10_000_000))
        .ok_or_else(|| io::Error::other("time out of range"))?;
    let utc_ft = filetime(ticks);
    // SAFETY: SYSTEMTIME is integers only, so all zeros is valid; it is overwritten below.
    let mut utc: SYSTEMTIME = unsafe { zeroed() };
    // SAFETY: FileTimeToSystemTime reads one FILETIME and writes one SYSTEMTIME, both live locals.
    if unsafe { FileTimeToSystemTime(&raw const utc_ft, &raw mut utc) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above; the local time is written by SystemTimeToTzSpecificLocalTime.
    let mut local: SYSTEMTIME = unsafe { zeroed() };
    // SAFETY: a null zone means the current time zone; the two SYSTEMTIMEs are live locals.
    if unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &raw const utc, &raw mut local) }
        == FALSE
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: FILETIME is integers only, so all zeros is valid; it is overwritten below.
    let mut local_ft: FILETIME = unsafe { zeroed() };
    // SAFETY: SystemTimeToFileTime reads one SYSTEMTIME and writes one FILETIME, both live locals.
    if unsafe { SystemTimeToFileTime(&raw const local, &raw mut local_ft) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    // Both FILETIMEs count from 1601: their difference is the offset in 100-ns ticks.
    let diff = i64::try_from(filetime_ticks(local_ft)).map_err(io::Error::other)?
        - i64::try_from(ticks).map_err(io::Error::other)?;
    i32::try_from(diff / 10_000_000).map_err(io::Error::other)
}

/// Whether `path` is a batch file, which only `cmd.exe` can run.
fn is_batch(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// The command interpreter that runs batch files: `%COMSPEC%`, else the system one.
fn comspec() -> PathBuf {
    env::var_os("COMSPEC")
        .filter(|c| !c.is_empty())
        .map_or_else(
            || PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            PathBuf::from,
        )
}

/// One argument in the MSVC C runtime's quoting (what `CommandLineToArgvW` reads back).
fn quote(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_owned();
    }
    let mut out = String::from("\"");
    let mut slashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => slashes += 1,
            '"' => {
                out.extend(repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
            }
            _ => {
                out.extend(repeat_n('\\', slashes));
                slashes = 0;
                out.push(c);
            }
        }
    }
    out.extend(repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// The program and its quoted arguments as one command line; a batch file goes through
/// `cmd.exe /d /s /c "..."`, which keeps the batch file's own quotes.
fn command_text(bin: &Path, args: &[String]) -> String {
    let words = once(quote(&bin.to_string_lossy()))
        .chain(args.iter().map(|a| quote(a)))
        .collect::<Vec<_>>();
    words.join(" ")
}

/// Runs `path` with `args` and inherits the environment, the console and the exit code: the
/// pod's wrapper waits for its pod and exits with the same code, since Windows cannot replace
/// a process. Returns only when the child could not be started.
pub(crate) fn exec_as(
    _argv0: &str,
    path: &Path,
    args: &[String],
    env: &[(String, String)],
) -> io::Error {
    let mut cmd = if is_batch(path) {
        let mut c = Command::new(comspec());
        c.raw_arg(format!("/d /s /c \"{}\"", command_text(path, args)));
        c
    } else {
        let mut c = Command::new(path);
        c.args(args);
        c
    };
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
    match cmd.status() {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(e) => e,
    }
}

/// An anonymous pipe as (read end, write end).
fn pipe() -> io::Result<(OwnedHandle, OwnedHandle)> {
    let mut read: HANDLE = null_mut();
    let mut write: HANDLE = null_mut();
    // SAFETY: CreatePipe writes two handles through the pointers, both live locals; no
    // security attributes are given, so the handles are not inherited.
    if unsafe { CreatePipe(&raw mut read, &raw mut write, null(), 0) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreatePipe succeeded, so `read` is a new open handle that nothing else owns.
    let read = unsafe { OwnedHandle::from_raw_handle(read) };
    // SAFETY: as above, for `write`.
    let write = unsafe { OwnedHandle::from_raw_handle(write) };
    Ok((read, write))
}

/// A job object that kills everything in it when its last handle closes.
fn new_job() -> io::Result<OwnedHandle> {
    // SAFETY: null attributes and a null name make an unnamed job; the result is checked below.
    let raw = unsafe { CreateJobObjectW(null(), null()) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateJobObjectW returned a new handle that nothing else owns.
    let job = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: JOBOBJECT_EXTENDED_LIMIT_INFORMATION is plain integers, so all zeros is valid.
    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
        .map_err(io::Error::other)?;
    // SAFETY: the call reads `size` bytes from `info`, a live local of exactly that size.
    let ok = unsafe {
        SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size,
        )
    };
    if ok == FALSE {
        return Err(io::Error::last_os_error());
    }
    Ok(job)
}

/// The agent's pseudoconsole, its pipe ends and its job: the output and input, resizes, and the
/// kill. Dropping it closes the pseudoconsole and, with it, the job.
#[derive(Debug)]
pub(crate) struct Pty {
    /// The pseudoconsole; `None` once it is closed.
    hpc: Mutex<Option<HPCON>>,
    /// Our end of the agent's input pipe.
    input: OwnedHandle,
    /// Our end of the agent's output pipe.
    output: OwnedHandle,
    /// Holds the agent and every process it starts.
    job: OwnedHandle,
}

impl Pty {
    pub(crate) fn output(&self) -> io::Result<File> {
        Ok(File::from(self.output.try_clone()?))
    }

    pub(crate) fn input(&self) -> io::Result<File> {
        Ok(File::from(self.input.try_clone()?))
    }

    pub(crate) fn resize(&self, ws: &Winsize) -> io::Result<()> {
        let guard = self.hpc.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(hpc) = *guard else {
            return Err(io::Error::other("the pseudoconsole is closed"));
        };
        let size = COORD {
            X: i16::try_from(ws.cols).map_err(io::Error::other)?,
            Y: i16::try_from(ws.rows).map_err(io::Error::other)?,
        };
        // SAFETY: hpc is open: it is read under the lock and only closed under the same lock.
        let hr = unsafe { ResizePseudoConsole(hpc, size) };
        if hr < 0 {
            return Err(hresult_error("ResizePseudoConsole", hr));
        }
        Ok(())
    }

    /// Closes the pseudoconsole: attached processes get `CTRL_CLOSE`.
    pub(crate) fn hang_up(&self) {
        let mut guard = self.hpc.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hpc) = guard.take() {
            // SAFETY: hpc came from CreatePseudoConsole and `take` empties the slot, so it is
            // closed exactly once.
            unsafe { ClosePseudoConsole(hpc) };
        }
    }

    /// Ends every process in the agent's job.
    pub(crate) fn kill_tree(&self) {
        // SAFETY: the job handle is open for as long as self lives; the exit code is a plain value.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.hang_up();
    }
}

/// The agent process.
#[derive(Debug)]
pub(crate) struct Child {
    process: OwnedHandle,
    pid: u32,
}

impl Child {
    pub(crate) fn id(&self) -> u32 {
        self.pid
    }

    /// Blocks until the agent exits, then returns its exit code.
    pub(crate) fn wait(&mut self) -> io::Result<ExitStatus> {
        // SAFETY: process is a process handle that self owns, open for the call.
        if unsafe { WaitForSingleObject(self.process.as_raw_handle(), INFINITE) } == WAIT_FAILED {
            return Err(io::Error::last_os_error());
        }
        let mut code = 0;
        // SAFETY: GetExitCodeProcess writes one u32 through the pointer, a live local.
        if unsafe { GetExitCodeProcess(self.process.as_raw_handle(), &raw mut code) } == FALSE {
            return Err(io::Error::last_os_error());
        }
        Ok(ExitStatus::from_raw(code))
    }
}

/// The block of `KEY=value` pairs (UTF-16, NUL-ended) that `CreateProcessW` takes: this process's
/// environment with `overrides` set.
fn env_block(overrides: &[(&str, &str)]) -> Vec<u16> {
    let mut vars: Vec<(OsString, OsString)> = env::vars_os().collect();
    for (k, v) in overrides {
        vars.retain(|(name, _)| !name.to_string_lossy().eq_ignore_ascii_case(k));
        vars.push((OsString::from(*k), OsString::from(*v)));
    }
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// Starts `bin` in a new pseudoconsole of size `ws`, inside a job, and returns both. The agent
/// starts suspended, is put in the job, then runs, so nothing it starts can escape the job.
pub(crate) fn spawn_agent(
    bin: &Path,
    _name: &str,
    args: &[String],
    env: &[(&str, &str)],
    dir: &Path,
    ws: &Winsize,
) -> io::Result<(Pty, Child)> {
    let (in_read, in_write) = pipe()?;
    let (out_read, out_write) = pipe()?;
    let size = COORD {
        X: i16::try_from(ws.cols).map_err(io::Error::other)?,
        Y: i16::try_from(ws.rows).map_err(io::Error::other)?,
    };
    let mut hpc: HPCON = 0;
    // SAFETY: both pipe ends are open handles that we own; hpc points at a live local that
    // receives the new pseudoconsole.
    let hr = unsafe {
        CreatePseudoConsole(
            size,
            in_read.as_raw_handle(),
            out_write.as_raw_handle(),
            0,
            &raw mut hpc,
        )
    };
    if hr < 0 {
        return Err(hresult_error("CreatePseudoConsole", hr));
    }
    // The pseudoconsole keeps its own copies of these two ends. Ours must close, or the output
    // pipe never reports its end.
    drop(in_read);
    drop(out_write);
    // From here on the Pty owns the pseudoconsole, so an early error closes it.
    let pty = Pty {
        hpc: Mutex::new(Some(hpc)),
        input: in_write,
        output: out_read,
        job: new_job()?,
    };
    let attrs = AttributeList::pseudoconsole(hpc)?;
    let line = if is_batch(bin) {
        format!(
            "\"{}\" /d /s /c \"{}\"",
            comspec().display(),
            command_text(bin, args)
        )
    } else {
        command_text(bin, args)
    };
    let mut line = wide(OsStr::new(&line));
    let block = env_block(env);
    let cwd = wide(dir.as_os_str());
    let mut si = STARTUPINFOEXW {
        // SAFETY: STARTUPINFOW is plain integers and pointers, so all zeros is valid; the
        // fields that matter are set below.
        StartupInfo: unsafe { zeroed() },
        lpAttributeList: attrs.as_ptr(),
    };
    si.StartupInfo.cb = u32::try_from(size_of::<STARTUPINFOEXW>()).map_err(io::Error::other)?;
    // SAFETY: PROCESS_INFORMATION is plain integers and handles, so all zeros is valid.
    let mut pi: PROCESS_INFORMATION = unsafe { zeroed() };
    // SAFETY: every pointer is to a live buffer or local that the call reads or writes for its
    // duration: the NUL-ended command line and cwd, the environment block, the attribute list
    // holding the pseudoconsole, and the output struct. Handles are not inherited, because the
    // pseudoconsole gives the agent its console.
    let ok = unsafe {
        CreateProcessW(
            null(),
            line.as_mut_ptr(),
            null(),
            null(),
            FALSE,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            block.as_ptr().cast(),
            cwd.as_ptr(),
            (&raw const si).cast::<STARTUPINFOW>(),
            &raw mut pi,
        )
    };
    if ok == FALSE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW returned `hProcess`, a new open handle that nothing else owns.
    let process = unsafe { OwnedHandle::from_raw_handle(pi.hProcess) };
    // SAFETY: CreateProcessW returned `hThread`, a new open handle that nothing else owns.
    let thread = unsafe { OwnedHandle::from_raw_handle(pi.hThread) };
    // SAFETY: both handles are open: `process` and `thread` above, and the job in `pty`.
    let assigned = unsafe { AssignProcessToJobObject(pty.job.as_raw_handle(), pi.hProcess) };
    if assigned == FALSE {
        let err = io::Error::last_os_error();
        // SAFETY: process is open; a failed start must not leave the agent running.
        unsafe { TerminateProcess(pi.hProcess, 1) };
        return Err(err);
    }
    // SAFETY: thread is the suspended main thread of the process started above.
    if unsafe { ResumeThread(pi.hThread) } == u32::MAX {
        return Err(io::Error::last_os_error());
    }
    drop(thread);
    Ok((
        pty,
        Child {
            process,
            pid: pi.dwProcessId,
        },
    ))
}

/// The attribute list that hands a pseudoconsole to a new process, freed on drop.
struct AttributeList {
    /// Word-aligned storage for the list; its size is set by the first call.
    buf: Vec<usize>,
}

impl AttributeList {
    fn pseudoconsole(hpc: HPCON) -> io::Result<Self> {
        let mut bytes = 0;
        // SAFETY: a null list with a count of 1 asks only for the size, which the call writes
        // through `bytes`; it fails with the size set, so the failure is expected.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 1, 0, &raw mut bytes) };
        let list = Self {
            buf: vec![0; bytes.div_ceil(size_of::<usize>())],
        };
        // SAFETY: buf holds `bytes` bytes, word-aligned, which the call initialises in place.
        if unsafe { InitializeProcThreadAttributeList(list.as_ptr(), 1, 0, &raw mut bytes) }
            == FALSE
        {
            return Err(io::Error::last_os_error());
        }
        let attribute =
            usize::try_from(PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE).map_err(io::Error::other)?;
        // SAFETY: the list was initialised above. This attribute takes the HPCON value itself
        // in the pointer slot (Microsoft's ConPTY sample passes `hpc`, not `&hpc`); the call
        // copies it into the list and never dereferences it.
        if unsafe {
            UpdateProcThreadAttribute(
                list.as_ptr(),
                0,
                attribute,
                std::ptr::without_provenance::<core::ffi::c_void>(hpc.cast_unsigned()),
                size_of::<HPCON>(),
                null_mut(),
                null(),
            )
        } == FALSE
        {
            return Err(io::Error::last_os_error());
        }
        Ok(list)
    }

    fn as_ptr(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
        self.buf.as_ptr().cast_mut().cast()
    }
}

impl Drop for AttributeList {
    fn drop(&mut self) {
        // SAFETY: the list was initialised in `pseudoconsole` and is deleted once, here.
        unsafe { DeleteProcThreadAttributeList(self.as_ptr()) };
    }
}

/// Opens a process handle with the given access, or `None` if Windows refuses.
fn open_process(pid: u32, access: u32) -> Option<OwnedHandle> {
    // SAFETY: OpenProcess takes plain values and returns a new handle or null.
    let raw = unsafe { OpenProcess(access, FALSE, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: the handle is new and open, and nothing else owns it.
    Some(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// Whether process `pid` is running. Access denied still counts as running: the process exists
/// but belongs to someone else.
pub(crate) fn alive(pid: i32) -> bool {
    let Ok(pid) = u32::try_from(pid) else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    let Some(process) = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION) else {
        // SAFETY: GetLastError takes no arguments and reads this thread's error code.
        return unsafe { GetLastError() } == ERROR_ACCESS_DENIED;
    };
    let mut code = 0;
    // SAFETY: GetExitCodeProcess writes one u32 through the pointer, a live local; the handle is
    // open for the call.
    let ok = unsafe { GetExitCodeProcess(process.as_raw_handle(), &raw mut code) };
    ok != FALSE && code == STILL_ACTIVE_CODE
}

/// One process from the Toolhelp snapshot and its memory and times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProcRow {
    pub(crate) pid: i32,
    pub(crate) ppid: i32,
    pub(crate) rss_kb: u64,
    pub(crate) elapsed: Duration,
    /// The executable's file name without `.exe`, lower-cased.
    pub(crate) exe: String,
}

/// The time now as FILETIME ticks (100 ns since 1601).
fn now_ticks() -> u64 {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(since.as_nanos() / 100).unwrap_or(0) + FILETIME_UNIX_EPOCH
}

/// Resident memory in KiB and the time since the process started. Zeros when Windows refuses
/// the process (system processes, or another user's without the rights).
fn memory_and_age(pid: u32) -> (u64, Duration) {
    let Some(process) = open_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)
        .or_else(|| open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION))
    else {
        return (0, Duration::ZERO);
    };
    // SAFETY: PROCESS_MEMORY_COUNTERS is plain integers, so all zeros is valid; cb is set below.
    let mut counters: PROCESS_MEMORY_COUNTERS = unsafe { zeroed() };
    counters.cb = u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap_or(0);
    let cb = counters.cb;
    // SAFETY: GetProcessMemoryInfo writes at most cb bytes into the live local `counters`.
    let rss_kb = if unsafe { GetProcessMemoryInfo(process.as_raw_handle(), &raw mut counters, cb) }
        == FALSE
    {
        0
    } else {
        // Bytes to KiB: a plain division, no rounding needed for a size readout.
        u64::try_from(counters.WorkingSetSize).unwrap_or(0) / 1024
    };
    // SAFETY: FILETIME is plain integers, so all zeros is valid; GetProcessTimes overwrites it.
    let mut created: FILETIME = unsafe { zeroed() };
    // SAFETY: as above.
    let mut exited: FILETIME = unsafe { zeroed() };
    // SAFETY: as above.
    let mut kernel: FILETIME = unsafe { zeroed() };
    // SAFETY: as above.
    let mut user: FILETIME = unsafe { zeroed() };
    // SAFETY: GetProcessTimes writes four FILETIMEs through the pointers, all live locals.
    let timed = unsafe {
        GetProcessTimes(
            process.as_raw_handle(),
            &raw mut created,
            &raw mut exited,
            &raw mut kernel,
            &raw mut user,
        )
    };
    let age = if timed == FALSE {
        Duration::ZERO
    } else {
        let started = filetime_ticks(created);
        Duration::from_nanos(now_ticks().saturating_sub(started).saturating_mul(100))
    };
    (rss_kb, age)
}

/// One row from the Toolhelp snapshot entry, with its memory and age.
fn process_row(e: &PROCESSENTRY32W) -> ProcRow {
    let len = e
        .szExeFile
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(e.szExeFile.len());
    let file = OsString::from_wide(&e.szExeFile[..len])
        .to_string_lossy()
        .to_lowercase();
    let exe = file
        .strip_suffix(".exe")
        .unwrap_or(file.as_str())
        .to_owned();
    let (rss_kb, elapsed) = memory_and_age(e.th32ProcessID);
    ProcRow {
        // Windows process ids are below 2^31, so they always fit an i32.
        pid: i32::try_from(e.th32ProcessID).unwrap_or(0),
        ppid: i32::try_from(e.th32ParentProcessID).unwrap_or(0),
        rss_kb,
        elapsed,
        exe,
    }
}

/// Every process on the machine, from one Toolhelp snapshot.
pub(crate) fn process_rows() -> io::Result<Vec<ProcRow>> {
    // SAFETY: CreateToolhelp32Snapshot takes plain values and returns a new handle or
    // INVALID_HANDLE_VALUE, which is checked below.
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the snapshot handle is new and nothing else owns it.
    let snap = unsafe { OwnedHandle::from_raw_handle(raw) };
    // SAFETY: PROCESSENTRY32W is plain integers and arrays, so all zeros is valid.
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = u32::try_from(size_of::<PROCESSENTRY32W>()).map_err(io::Error::other)?;
    // SAFETY: Process32FirstW writes one PROCESSENTRY32W, whose dwSize is set above.
    let mut more = unsafe { Process32FirstW(snap.as_raw_handle(), &raw mut entry) } != FALSE;
    let mut rows = Vec::new();
    while more {
        rows.push(process_row(&entry));
        // SAFETY: as for Process32FirstW above; the snapshot and entry are still live.
        more = unsafe { Process32NextW(snap.as_raw_handle(), &raw mut entry) } != FALSE;
    }
    Ok(rows)
}

/// The command line of `pid`, read from its process parameters with `NtQueryInformationProcess`.
pub(crate) fn command_line(pid: i32) -> io::Result<String> {
    let pid = u32::try_from(pid).map_err(io::Error::other)?;
    let process = open_process(pid, PROCESS_QUERY_INFORMATION | PROCESS_VM_READ)
        .ok_or_else(io::Error::last_os_error)?;
    let mut needed: u32 = 0;
    // SAFETY: a null buffer with length 0 only asks for the size, which is written to `needed`.
    // The call fails with STATUS_INFO_LENGTH_MISMATCH here, and that is expected.
    unsafe {
        NtQueryInformationProcess(
            process.as_raw_handle(),
            ProcessCommandLineInformation,
            null_mut(),
            0,
            &raw mut needed,
        )
    };
    // Word-aligned storage: the UNICODE_STRING at the front needs pointer alignment.
    let mut buf = vec![
        0usize;
        usize::try_from(needed)
            .unwrap_or(0)
            .div_ceil(size_of::<usize>())
    ];
    let len = u32::try_from(buf.len() * size_of::<usize>()).map_err(io::Error::other)?;
    // SAFETY: the call writes at most `len` bytes into buf, which is live and that long. The
    // UNICODE_STRING it writes at the front points at string data later in the same buffer.
    let status = unsafe {
        NtQueryInformationProcess(
            process.as_raw_handle(),
            ProcessCommandLineInformation,
            buf.as_mut_ptr().cast(),
            len,
            &raw mut needed,
        )
    };
    if status < 0 {
        return Err(io::Error::other(format!(
            "NtQueryInformationProcess failed: {status:#010x}"
        )));
    }
    // SAFETY: the call succeeded, so the first bytes of buf hold a UNICODE_STRING.
    let text: UNICODE_STRING = unsafe { read_unaligned(buf.as_ptr().cast()) };
    if text.Buffer.is_null() {
        return Ok(String::new());
    }
    let units = usize::from(text.Length) / 2;
    // SAFETY: Buffer points at Length bytes of string data inside buf, which is alive here.
    let wide_text = unsafe { std::slice::from_raw_parts(text.Buffer, units) };
    Ok(String::from_utf16_lossy(wide_text))
}

/// The number of code units before the NUL that ends the UTF-16 string at `p`.
///
/// # Safety
///
/// `p` must point at a NUL-ended UTF-16 string.
unsafe fn wide_len(p: *const u16) -> usize {
    let mut len = 0;
    loop {
        // SAFETY: the string is NUL-ended (the caller's promise), so every offset up to the NUL is
        // inside it.
        let at = unsafe { p.add(len) };
        // SAFETY: at points at a code unit of that string.
        if unsafe { *at } == 0 {
            return len;
        }
        len += 1;
    }
}

/// Splits a command line the way the program's own `argv` would see it, with `CommandLineToArgvW`.
#[expect(
    dead_code,
    reason = "only procs::argv reads it, and adopt, which asks, is Unix-only"
)]
pub(crate) fn split_command_line(line: &str) -> Vec<String> {
    if line.trim().is_empty() {
        return Vec::new();
    }
    let text = wide(OsStr::new(line));
    let mut count: i32 = 0;
    // SAFETY: text is NUL-ended and lives for the call; count is a live local for the count.
    let argv = unsafe { CommandLineToArgvW(text.as_ptr(), &raw mut count) };
    if argv.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for i in 0..usize::try_from(count).unwrap_or(0) {
        // SAFETY: argv holds `count` pointers, so the offset `i` is inside that array.
        let slot = unsafe { argv.add(i) };
        // SAFETY: slot points at one of those pointers; each is a NUL-ended string.
        let p = unsafe { *slot };
        // SAFETY: p is a NUL-ended string, so `wide_len` stops at its end.
        let len = unsafe { wide_len(p) };
        // SAFETY: p points at len code units, all inside that string.
        let units = unsafe { std::slice::from_raw_parts(p, len) };
        out.push(String::from_utf16_lossy(units));
    }
    // SAFETY: argv came from CommandLineToArgvW and is freed exactly once, here.
    unsafe { LocalFree(argv.cast()) };
    out
}

/// The full path of the program image of `pid`.
pub(crate) fn image_path(pid: i32) -> io::Result<PathBuf> {
    let pid = u32::try_from(pid).map_err(io::Error::other)?;
    let process = open_process(pid, PROCESS_QUERY_LIMITED_INFORMATION)
        .ok_or_else(io::Error::last_os_error)?;
    let mut buf = vec![0u16; 32_768];
    let mut len = u32::try_from(buf.len()).map_err(io::Error::other)?;
    // SAFETY: the call writes at most len code units into buf, which is live and that long, and
    // sets len to the number it wrote.
    if unsafe {
        QueryFullProcessImageNameW(process.as_raw_handle(), 0, buf.as_mut_ptr(), &raw mut len)
    } == FALSE
    {
        return Err(io::Error::last_os_error());
    }
    let written = usize::try_from(len).unwrap_or(0);
    Ok(PathBuf::from(OsString::from_wide(&buf[..written])))
}

/// The sender the console control handler writes to. Set once by `console_signals`.
static CONSOLE_EVENTS: Mutex<Option<mpsc::Sender<i32>>> = Mutex::new(None);

/// The console control handler. It runs on a thread Windows starts, so it only sends a signal.
unsafe extern "system" fn on_console_event(ctrl: u32) -> BOOL {
    let sig = match ctrl {
        CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => SIGHUP,
        CTRL_BREAK_EVENT => SIGTERM,
        // Ctrl+C is a key in raw mode, so it is not handled here: Windows keeps its default.
        _ => return FALSE,
    };
    if let Some(tx) = CONSOLE_EVENTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        let _ = tx.send(sig);
    }
    TRUE
}

/// Console events as signal numbers: SIGWINCH on a size change (polled, since Windows sends no
/// resize signal to a console program), SIGHUP on close, logoff or shutdown, SIGTERM on
/// Ctrl+Break.
pub(crate) fn console_signals() -> io::Result<mpsc::Receiver<i32>> {
    let (tx, rx) = mpsc::channel();
    *CONSOLE_EVENTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(tx.clone());
    // SAFETY: on_console_event has the PHANDLER_ROUTINE signature and lives for the whole program.
    if unsafe { SetConsoleCtrlHandler(Some(on_console_event), TRUE) } == FALSE {
        return Err(io::Error::last_os_error());
    }
    let size = || winsize(()).ok().map(|w| (w.rows, w.cols));
    thread::spawn(move || {
        let mut last = size();
        loop {
            thread::sleep(RESIZE_POLL);
            let now = size();
            if now != last {
                last = now;
                if tx.send(SIGWINCH).is_err() {
                    break;
                }
            }
        }
    });
    Ok(rx)
}
