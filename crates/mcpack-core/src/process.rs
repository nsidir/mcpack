//! Processes and the computer they run on, asked directly from the system: no helper programs, which
//! take long to start and make console windows flash up on Windows.

/// Is this process still running? `started` is what [`start_time`] said about it earlier: ids are used
/// again, so another program can have the same one by now.
pub fn is_alive(pid: Option<u32>, started: Option<u64>) -> bool {
    match pid.map(os::probe) {
        Some(Probe::Running(now)) => !matches!((now, started), (Some(a), Some(b)) if a != b),
        _ => false,
    }
}

/// When a process began, in a unit of the system's own. Only good for comparing.
pub fn start_time(pid: u32) -> Option<u64> {
    match os::probe(pid) {
        Probe::Running(t) => t,
        Probe::Gone => None,
    }
}

/// Processor time a process has used so far: tells one that works from one that hangs.
pub fn cpu_time(pid: u32) -> Option<std::time::Duration> {
    os::cpu_time(pid)
}

/// End a process and the programs it started.
pub fn kill(pid: u32) {
    os::kill(pid);
}

/// Ask a game to close, as its window's close button does. `false` if it cannot be asked.
pub fn ask_to_end(pid: u32) -> bool {
    os::ask_to_end(pid)
}

/// A lock between processes. The system drops it with the process that holds it, whatever happens.
pub struct FileLock(#[allow(dead_code)] std::fs::File);

impl FileLock {
    /// `None` while another process has it.
    pub fn take(path: &std::path::Path) -> std::io::Result<Option<Self>> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        Ok(os::lock(path)?.map(Self))
    }

    /// Wait for it, at most `patience` long. Without a lock when the drive knows none (some network
    /// drives). `on_wait` is called once when it takes longer.
    pub async fn wait(path: &std::path::Path, patience: std::time::Duration, on_wait: impl FnOnce()) -> std::io::Result<Option<Self>> {
        let started = std::time::Instant::now();
        let mut on_wait = Some(on_wait);
        loop {
            match Self::take(path) {
                Ok(Some(l)) => return Ok(Some(l)),
                Ok(None) => {}
                Err(e) => {
                    tracing::debug!("cannot lock {}: {e}", path.display());
                    return Ok(None);
                }
            }
            if started.elapsed() > patience {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "another mcpack program has been working on this for too long; close it and try again"));
            }
            if started.elapsed() > std::time::Duration::from_secs(1) {
                if let Some(f) = on_wait.take() {
                    f();
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }
}

/// Memory of this computer in MB.
pub fn total_memory_mb() -> Option<u64> {
    os::total_memory().map(|b| b / (1024 * 1024)).filter(|mb| *mb > 0)
}

/// `10.0.22631` on Windows, where version files of the game ask for it.
pub fn os_version() -> Option<String> {
    os::version()
}

/// A program that runs in the background: without a console window on Windows.
pub fn background(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    #[allow(unused_mut)]
    let mut c = tokio::process::Command::new(program);
    #[cfg(windows)]
    c.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    c
}

enum Probe {
    Gone,
    /// With its start time, where the system tells it.
    Running(Option<u64>),
}

#[cfg(unix)]
mod os {
    use super::Probe;

    pub fn probe(pid: u32) -> Probe {
        if cfg!(target_os = "linux") {
            // `123 (any (name)) S 1 …`: the state is the first field after the name, the start time the 20th.
            let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { return Probe::Gone };
            let fields: Vec<&str> = stat.rsplit_once(')').map(|(_, rest)| rest.split_whitespace().collect()).unwrap_or_default();
            return match fields.first() {
                // Ended, but its parent has not asked for the result yet.
                Some(&"Z" | &"X") => Probe::Gone,
                _ => Probe::Running(fields.get(19).and_then(|t| t.parse().ok())),
            };
        }
        let Ok(pid) = i32::try_from(pid) else { return Probe::Gone };
        // SAFETY: signal 0 only asks whether the process exists.
        let exists = unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if exists {
            Probe::Running(None)
        } else {
            Probe::Gone
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub fn cpu_time(pid: u32) -> Option<std::time::Duration> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // Time in the program and in the system for it: the 12th and 13th field after the name.
        let ticks: u64 = stat.rsplit_once(')')?.1.split_whitespace().skip(11).take(2).map(|t| t.parse::<u64>().ok()).sum::<Option<u64>>()?;
        // SAFETY: only asks for a number.
        let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|n| *n > 0)?;
        Some(std::time::Duration::from_millis(ticks * 1000 / per_second))
    }

    #[cfg(target_os = "macos")]
    pub fn cpu_time(pid: u32) -> Option<std::time::Duration> {
        let out = std::process::Command::new("ps").args(["-o", "time=", "-p", &pid.to_string()]).output().ok()?;
        // `1:02:03.45`
        let seconds = String::from_utf8(out.stdout).ok()?.trim().split(':').try_fold(0.0, |sum, part| Some(sum * 60.0 + part.parse::<f64>().ok()?))?;
        std::time::Duration::try_from_secs_f64(seconds).ok()
    }

    pub fn version() -> Option<String> {
        None
    }

    pub fn kill(pid: u32) {
        // 0 and negative numbers mean groups of processes.
        let Some(pid) = i32::try_from(pid).ok().filter(|p| *p > 1) else { return };
        // SAFETY: plain system calls without pointers. Only a group the game itself leads is ended as a whole.
        unsafe {
            if libc::getpgid(pid) == pid {
                libc::kill(-pid, libc::SIGKILL);
            }
            libc::kill(pid, libc::SIGKILL);
        }
    }

    pub fn ask_to_end(pid: u32) -> bool {
        // SAFETY: as above.
        i32::try_from(pid).is_ok_and(|p| p > 1 && unsafe { libc::kill(p, libc::SIGTERM) } == 0)
    }

    pub fn lock(path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
        use std::os::fd::AsRawFd;
        let f = std::fs::File::options().create(true).truncate(false).write(true).open(path)?;
        // SAFETY: the file is open.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(f));
        }
        match std::io::Error::last_os_error() {
            e if e.kind() == std::io::ErrorKind::WouldBlock => Ok(None),
            e => Err(e),
        }
    }

    #[cfg(target_os = "macos")]
    pub fn total_memory() -> Option<u64> {
        let mut bytes = 0u64;
        let mut len = std::mem::size_of::<u64>();
        // SAFETY: the name ends with a zero, and `len` is the size of the buffer.
        let r = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&mut bytes as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) };
        (r == 0).then_some(bytes)
    }

    #[cfg(not(target_os = "macos"))]
    pub fn total_memory() -> Option<u64> {
        let info = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = info.lines().find_map(|l| l.strip_prefix("MemTotal:"))?.trim().trim_end_matches("kB").trim().parse().ok()?;
        Some(kb * 1024)
    }
}

#[cfg(windows)]
mod os {
    use super::Probe;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, FILETIME, HANDLE, WAIT_TIMEOUT};
    use windows_sys::Wdk::System::SystemServices::RtlGetVersion;
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX, OSVERSIONINFOW};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, WaitForSingleObject, CREATE_NO_WINDOW, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    };

    pub fn probe(pid: u32) -> Probe {
        // SAFETY: the handle is checked before it is used and closed once.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid);
            if h.is_null() {
                // There is one, but it belongs to somebody else.
                return if GetLastError() == ERROR_ACCESS_DENIED { Probe::Running(None) } else { Probe::Gone };
            }
            let running = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            let times = times(h);
            CloseHandle(h);
            match running {
                true => Probe::Running(times.map(|(created, _)| created)),
                false => Probe::Gone,
            }
        }
    }

    pub fn cpu_time(pid: u32) -> Option<std::time::Duration> {
        // SAFETY: as above.
        unsafe {
            let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if h.is_null() {
                return None;
            }
            let times = times(h);
            CloseHandle(h);
            // In steps of 100 ns.
            times.map(|(_, used)| std::time::Duration::from_micros(used / 10))
        }
    }

    /// When a process was created and how long it has used processors since, in steps of 100 ns.
    ///
    /// # Safety
    /// `h` must be an open handle of a process.
    unsafe fn times(h: HANDLE) -> Option<(u64, u64)> {
        let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: the times are plain numbers, and the caller says that the handle is good.
        let known = unsafe { GetProcessTimes(h, &mut created, &mut exited, &mut kernel, &mut user) } != 0;
        let number = |t: FILETIME| ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64;
        known.then(|| (number(created), number(kernel) + number(user)))
    }

    pub fn version() -> Option<String> {
        // SAFETY: plain data again. Unlike GetVersionEx, this function tells programs the truth.
        unsafe {
            let mut v: OSVERSIONINFOW = std::mem::zeroed();
            v.dwOSVersionInfoSize = std::mem::size_of::<OSVERSIONINFOW>() as u32;
            (RtlGetVersion(&mut v) == 0).then(|| format!("{}.{}.{}", v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber))
        }
    }

    fn taskkill(pid: u32, how: &[&str]) -> bool {
        use std::os::windows::process::CommandExt;
        let mut c = std::process::Command::new("taskkill");
        c.args(["/PID", &pid.to_string()]).args(how).creation_flags(CREATE_NO_WINDOW).output().is_ok_and(|o| o.status.success())
    }

    pub fn kill(pid: u32) {
        // Mods start helpers of their own (browsers, crash windows); /T ends them as well.
        taskkill(pid, &["/T", "/F"]);
    }

    pub fn ask_to_end(pid: u32) -> bool {
        // Without /F, its windows are told to close.
        taskkill(pid, &[])
    }

    pub fn lock(path: &std::path::Path) -> std::io::Result<Option<std::fs::File>> {
        use std::os::windows::fs::OpenOptionsExt;
        // Nobody else may open it while it is open here.
        match std::fs::File::options().create(true).truncate(false).write(true).share_mode(0).open(path) {
            Ok(f) => Ok(Some(f)),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn total_memory() -> Option<u64> {
        // SAFETY: the structure is plain data, and its length is set as the function asks for.
        unsafe {
            let mut m: MEMORYSTATUSEX = std::mem::zeroed();
            m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
            (GlobalMemoryStatusEx(&mut m) != 0).then_some(m.ullTotalPhys)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_process_and_others() {
        let me = std::process::id();
        let started = start_time(me);
        assert!(is_alive(Some(me), None) && is_alive(Some(me), started));
        assert!(!is_alive(None, None));
        // The id now belongs to another program.
        if let Some(t) = started {
            assert!(!is_alive(Some(me), Some(t + 1)));
        }
    }

    #[test]
    fn ended_processes_are_gone() {
        let (program, args): (&str, &[&str]) = if cfg!(windows) { ("ping", &["-n", "30", "127.0.0.1"]) } else { ("sleep", &["30"]) };
        let mut child = std::process::Command::new(program).args(args).stdout(std::process::Stdio::null()).spawn().unwrap();
        let (pid, started) = (child.id(), start_time(child.id()));
        assert!(is_alive(Some(pid), started));
        kill(pid);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while is_alive(Some(pid), started) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!is_alive(Some(pid), started), "also before anyone asked for its result");
        assert!(!child.wait().unwrap().success());
    }

    #[test]
    fn work_shows_in_the_processor_time() {
        let me = std::process::id();
        let before = cpu_time(me).expect("known on every system we build for");
        let started = std::time::Instant::now();
        let mut n = 0u64;
        while cpu_time(me).unwrap() < before + std::time::Duration::from_millis(60) {
            assert!(started.elapsed() < std::time::Duration::from_secs(20), "stays the same");
            for i in 0..1_000_000u64 {
                n = std::hint::black_box(n.wrapping_mul(31).wrapping_add(i));
            }
        }
        assert!(cpu_time(u32::MAX - 7).is_none());
    }

    #[test]
    fn locks() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a/b.lock");
        let first = FileLock::take(&p).unwrap();
        assert!(first.is_some() && FileLock::take(&p).unwrap().is_none());
        drop(first);
        assert!(FileLock::take(&p).unwrap().is_some());
    }

    #[test]
    fn memory_is_plausible() {
        let mb = total_memory_mb().expect("known on every system we build for");
        assert!((256..64 * 1024 * 1024).contains(&mb), "{mb}");
        assert_eq!(os_version().is_some_and(|v| v.split('.').count() == 3), cfg!(windows));
    }
}
