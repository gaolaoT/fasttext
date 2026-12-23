use std::process::Command;
use std::time::Duration;

use crate::ParseResult;

/// Resource limits applied to an isolated parser worker subprocess.
#[derive(Debug, Clone, Copy)]
pub struct WorkerLimits {
    /// Hard memory ceiling in bytes (applied via Windows Job Object on Windows).
    pub max_memory_bytes: usize,
    /// Wall-clock timeout before force-killing the worker process.
    pub timeout: Duration,
}

impl Default for WorkerLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 256 * 1024 * 1024, // 256 MiB
            timeout: Duration::from_secs(15),
        }
    }
}

/// Spawns `cmd` inside a memory-bounded, timeout-enforced sandbox.
/// - On Windows: creates a Job Object with `JOB_OBJECT_LIMIT_PROCESS_MEMORY` and
///   `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, assigns the child PID, and terminates on timeout.
/// - On non-Windows platforms: runs the process with timeout polling so Linux dev/CI builds pass.
#[cfg(windows)]
pub fn run_sandboxed_command(mut cmd: Command, limits: WorkerLimits) -> ParseResult<Vec<u8>> {
    use std::io::Read;
    use std::os::windows::io::AsRawHandle;
    use std::process::Stdio;
    use std::time::Instant;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_JOB_MEMORY, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };

    use crate::ParseError;

    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn()?;

    let job: HANDLE = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
    if job.is_null() {
        let _ = child.kill();
        return Err(ParseError::Sandbox("CreateJobObjectW failed".to_string()));
    }

    let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_PROCESS_MEMORY
        | JOB_OBJECT_LIMIT_JOB_MEMORY
        | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    info.ProcessMemoryLimit = limits.max_memory_bytes;
    info.JobMemoryLimit = limits.max_memory_bytes;

    let configured = unsafe {
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
    };
    if configured == 0 {
        unsafe { CloseHandle(job) };
        let _ = child.kill();
        return Err(ParseError::Sandbox(
            "SetInformationJobObject failed".to_string(),
        ));
    }

    let process_handle = child.as_raw_handle() as HANDLE;
    let assigned = unsafe { AssignProcessToJobObject(job, process_handle) };
    if assigned == 0 {
        unsafe { CloseHandle(job) };
        let _ = child.kill();
        return Err(ParseError::Sandbox(
            "AssignProcessToJobObject failed".to_string(),
        ));
    }

    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let mut stdout_buf = Vec::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = out.read_to_end(&mut stdout_buf);
            }
            unsafe { CloseHandle(job) };
            if !status.success() {
                return Err(ParseError::Sandbox(format!(
                    "worker exited with status {status}"
                )));
            }
            return Ok(stdout_buf);
        }

        if start.elapsed() >= limits.timeout {
            unsafe {
                TerminateJobObject(job, 1);
                CloseHandle(job);
            }
            let _ = child.wait();
            return Err(ParseError::Sandbox("worker timed out and was killed".to_string()));
        }

        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(not(windows))]
pub fn run_sandboxed_command(mut cmd: Command, limits: WorkerLimits) -> ParseResult<Vec<u8>> {
    use std::io::Read;
    use std::process::Stdio;
    use std::time::Instant;

    use crate::ParseError;

    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    let start = Instant::now();

    loop {
        if let Some(status) = child.try_wait()? {
            let mut stdout_buf = Vec::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = out.read_to_end(&mut stdout_buf);
            }
            if !status.success() {
                return Err(ParseError::Sandbox(format!(
                    "worker exited with status {status}"
                )));
            }
            return Ok(stdout_buf);
        }

        if start.elapsed() >= limits.timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(ParseError::Sandbox(
                "worker timed out and was killed (non-Windows stub)".to_string(),
            ));
        }

        std::thread::sleep(Duration::from_millis(25));
    }
}
