//! Windows-only safeguards. Set up the whole job before any media work or spawn.
use serde_json::{json, Value};
use std::mem::size_of;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{GetLastError, ERROR_ALREADY_EXISTS, FILETIME, HANDLE},
    System::{
        Diagnostics::Debug::{
            GetErrorMode, SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX,
            SEM_NOOPENFILEERRORBOX,
        },
        JobObjects::*,
        SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX},
        Threading::{CreateMutexW, GetCurrentProcess, GetSystemTimes, IDLE_PRIORITY_CLASS},
    },
};

const CPU_PERCENT: u32 = 10;
const MEMORY_MIB: usize = 256;
const SAMPLE: Duration = Duration::from_millis(250);
const MAX_PAUSE: Duration = Duration::from_secs(5);
const DEADLINE: Duration = Duration::from_secs(30);

fn check(ok: i32, action: &str) -> Result<(), String> {
    if ok == 0 {
        return Err(format!("{action}: {}", std::io::Error::last_os_error()));
    }
    Ok(())
}

fn install_job() -> Result<HANDLE, String> {
    // SAFETY: Both job structures are initialized, and the handles are private
    // and noninheritable. Children inherit membership, not the job handle.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(format!(
                "cannot create job: {}",
                std::io::Error::last_os_error()
            ));
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION {
            BasicLimitInformation: JOBOBJECT_BASIC_LIMIT_INFORMATION {
                LimitFlags: JOB_OBJECT_LIMIT_PRIORITY_CLASS
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
                PriorityClass: IDLE_PRIORITY_CLASS,
                ..Default::default()
            },
            JobMemoryLimit: MEMORY_MIB * 1024 * 1024,
            ..Default::default()
        };
        check(
            SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ),
            "memory and priority limits",
        )?;
        let rate = JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
            ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
            Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                CpuRate: CPU_PERCENT * 100,
            },
        };
        check(
            SetInformationJobObject(
                raw,
                JobObjectCpuRateControlInformation,
                (&raw const rate).cast(),
                size_of_val(&rate) as u32,
            ),
            "CPU limit",
        )?;
        check(
            AssignProcessToJobObject(raw, GetCurrentProcess()),
            "joining limited job",
        )?;
        // Closing the last handle kills the entire job, including this process.
        // Keep it until OS process teardown, including on Ctrl+C or timeout.
        std::mem::forget(job);
        Ok(raw)
    }
}

fn single_instance() -> Result<OwnedHandle, String> {
    // SAFETY: The name is NUL-terminated. A non-null handle is owned by us.
    unsafe {
        let raw = CreateMutexW(
            null(),
            0,
            windows_sys::w!(r"Local\ScreenCraft.BackgroundBench"),
        );
        if raw.is_null() {
            return Err(format!(
                "cannot reserve bench slot: {}",
                std::io::Error::last_os_error()
            ));
        }
        let exists = GetLastError() == ERROR_ALREADY_EXISTS;
        let lock = OwnedHandle::from_raw_handle(raw);
        if exists {
            return Err("a benchmark is already running in this session".into());
        }
        Ok(lock)
    }
}

#[derive(Clone, Copy)]
struct Usage {
    idle: u64,
    total: u64,
    memory_percent: u32,
}

impl Usage {
    fn read() -> Result<Self, String> {
        let ticks = |v: FILETIME| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime);
        let mut idle = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let mut mem = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: All output buffers are valid for the duration of these calls.
        unsafe {
            check(
                GetSystemTimes(&mut idle, &mut kernel, &mut user),
                "system CPU sample",
            )?;
            check(GlobalMemoryStatusEx(&mut mem), "system memory sample")?;
        }
        Ok(Self {
            idle: ticks(idle),
            total: ticks(kernel) + ticks(user),
            memory_percent: mem.dwMemoryLoad,
        })
    }

    fn busy_since(self, last: Self) -> bool {
        // Windows counts idle time as part of kernel time.
        let total = self.total.saturating_sub(last.total);
        let idle = self.idle.saturating_sub(last.idle);
        self.memory_percent >= 85 || total == 0 || idle > total || idle * 100 <= total * 30
    }
}

pub struct Limits {
    _lock: OwnedHandle,
    job: HANDLE,
    start: Instant,
    last: Instant,
    usage: Usage,
    paused: Duration,
}

impl Limits {
    pub fn install() -> Result<Self, String> {
        // SAFETY: Before starting any threads, suppress OS error dialogs for
        // this process and the publisher that inherits its error mode.
        unsafe {
            SetErrorMode(
                GetErrorMode()
                    | SEM_FAILCRITICALERRORS
                    | SEM_NOGPFAULTERRORBOX
                    | SEM_NOOPENFILEERRORBOX,
            );
        }
        let lock = single_instance()?;
        let job = install_job()?;
        // Also bounds blocking pipe operations and unsuccessful child shutdown.
        std::thread::Builder::new()
            .name("deadline".into())
            .spawn(|| {
                std::thread::sleep(DEADLINE);
                std::process::exit(2);
            })
            .map_err(|e| e.to_string())?;
        let start = Instant::now();
        let mut limits = Self {
            _lock: lock,
            job,
            start,
            last: start,
            usage: Usage::read()?,
            paused: Duration::ZERO,
        };
        std::thread::sleep(SAMPLE);
        limits.checkpoint()?;
        Ok(limits)
    }

    pub fn checkpoint(&mut self) -> Result<(), String> {
        while self.last.elapsed() >= SAMPLE {
            let now = Usage::read()?;
            let busy = now.busy_since(self.usage);
            self.last = Instant::now();
            self.usage = now;
            if !busy {
                break;
            }
            if self.paused >= MAX_PAUSE {
                return Err("system busy, deferred after 5 seconds of pauses".into());
            }
            std::thread::sleep(SAMPLE);
            self.paused += self.last.elapsed();
        }
        Ok(())
    }

    pub fn stats(&self) -> Result<Value, String> {
        let mut memory = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let mut cpu = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        // SAFETY: The job lives for the process lifetime. The output structures
        // match their corresponding information classes and byte lengths.
        unsafe {
            check(
                QueryInformationJobObject(
                    self.job,
                    JobObjectExtendedLimitInformation,
                    (&raw mut memory).cast(),
                    size_of_val(&memory) as u32,
                    null_mut(),
                ),
                "job memory",
            )?;
            check(
                QueryInformationJobObject(
                    self.job,
                    JobObjectBasicAccountingInformation,
                    (&raw mut cpu).cast(),
                    size_of_val(&cpu) as u32,
                    null_mut(),
                ),
                "job CPU time",
            )?;
        }
        Ok(json!({
            "cpu_limit_percent": CPU_PERCENT,
            "memory_limit_mib": MEMORY_MIB,
            "priority": "idle",
            "elapsed_ms": self.start.elapsed().as_millis(),
            "paused_ms": self.paused.as_millis(),
            "peak_job_memory_bytes": memory.PeakJobMemoryUsed,
            "job_cpu_ms": (cpu.TotalKernelTime + cpu.TotalUserTime) / 10_000,
            "processes": cpu.TotalProcesses
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pause_when_busy_or_sample_is_invalid() {
        let last = Usage {
            idle: 40,
            total: 100,
            memory_percent: 20,
        };
        let next = Usage {
            idle: 71,
            total: 200,
            ..last
        };
        assert!(!next.busy_since(last));
        assert!(Usage { idle: 70, ..next }.busy_since(last));
        assert!(Usage {
            memory_percent: 85,
            ..next
        }
        .busy_since(last));
        assert!(last.busy_since(last));
    }
}
