//! The service: keeps one agent running in every active user session.

use crate::{EXIT_HOTKEY_TAKEN, EXIT_SETUP_FAILED, HOTKEY_TEXT, Result, SERVICE_NAME, util::wide};
use std::{
    collections::HashMap,
    ffi::OsString,
    fs::File,
    io::{self, Write},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr::{null, null_mut},
    sync::mpsc::{self, RecvTimeoutError},
    time::{Duration, Instant},
};
use windows_service::{
    define_windows_service,
    service::{
        ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus,
        ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use windows_sys::Win32::{
    Foundation::*,
    System::{
        Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock},
        JobObjects::*,
        RemoteDesktop::*,
        SystemInformation::GetLocalTime,
        Threading::*,
    },
};

/// How often to check for agents that have died.
const POLL: Duration = Duration::from_secs(5);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

define_windows_service!(ffi_service_main, service_main);

pub fn run() -> Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)
        .map_err(|e| format!("this command is for Windows itself; use `install` ({e})"))?;
    Ok(())
}

fn service_main(_: Vec<OsString>) {
    let mut log = Log::open();
    if let Err(e) = serve(&mut log) {
        log.line(&format!("Service failed: {e}"));
    }
}

enum Event {
    Stop,
    SessionChange,
}

fn serve(log: &mut Log) -> Result<()> {
    let (tx, rx) = mpsc::channel();
    let status = service_control_handler::register(SERVICE_NAME, move |control| {
        let event = match control {
            ServiceControl::Stop | ServiceControl::Shutdown => Event::Stop,
            ServiceControl::SessionChange(_) => Event::SessionChange,
            ServiceControl::Interrogate => return ServiceControlHandlerResult::NoError,
            _ => return ServiceControlHandlerResult::NotImplemented,
        };
        let _ = tx.send(event);
        ServiceControlHandlerResult::NoError
    })?;
    let report = |state, code| {
        status.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP
                    | ServiceControlAccept::SHUTDOWN
                    | ServiceControlAccept::SESSION_CHANGE
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        })
    };

    report(ServiceState::Running, 0)?;
    log.line("Service started");
    let outcome = supervise(&rx, log);
    log.line("Service stopped");
    report(
        ServiceState::Stopped,
        if outcome.is_ok() {
            0
        } else {
            ERROR_GEN_FAILURE
        },
    )?;
    outcome
}

fn supervise(events: &mpsc::Receiver<Event>, log: &mut Log) -> Result<()> {
    let job = kill_on_close_job()?; // dropping it ends every agent
    let mut agents: HashMap<u32, Slot> = HashMap::new();
    let mut listing_failed = false;
    loop {
        match active_sessions() {
            Ok(active) => {
                listing_failed = false;
                agents.retain(|id, slot| active.contains(id) || slot.is_running());
                for id in active {
                    agents.entry(id).or_default().ensure_running(id, &job, log);
                }
            }
            // Running agents carry on; log once rather than at every pass.
            Err(e) => {
                if !listing_failed {
                    log.line(&format!("Could not list sessions: {e}"));
                }
                listing_failed = true;
            }
        }
        match events.recv_timeout(POLL) {
            Ok(Event::SessionChange) | Err(RecvTimeoutError::Timeout) => {}
            Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

/// Delay before restarting an agent; grows while it keeps failing.
#[derive(Default)]
struct Backoff(Duration);

impl Backoff {
    /// Delay to use after an agent that ran for `ran` (zero if it never started).
    fn next(&mut self, ran: Duration) -> Duration {
        if ran > MAX_BACKOFF {
            self.0 = Duration::ZERO;
        }
        let delay = self.0;
        self.0 = (delay * 2).clamp(POLL, MAX_BACKOFF);
        delay
    }
}

fn describe_exit(code: u32) -> String {
    if code == EXIT_HOTKEY_TAKEN as u32 {
        format!("{HOTKEY_TEXT} is in use by another program")
    } else if code == EXIT_SETUP_FAILED as u32 {
        "agent could not set up its windows or hotkey".into()
    } else {
        format!("agent exited with code {code:#x}")
    }
}

/// The agent belonging to one session.
#[derive(Default)]
struct Slot {
    process: Option<(OwnedHandle, Instant)>,
    retry_at: Option<Instant>,
    backoff: Backoff,
}

impl Slot {
    fn is_running(&self) -> bool {
        self.process.as_ref().is_some_and(|(process, _)| {
            (unsafe { WaitForSingleObject(process.as_raw_handle(), 0) }) == WAIT_TIMEOUT
        })
    }

    fn ensure_running(&mut self, session: u32, job: &OwnedHandle, log: &mut Log) {
        if self.is_running() {
            return;
        }
        if let Some((process, started)) = self.process.take() {
            let mut code = 0;
            let reason =
                match check(unsafe { GetExitCodeProcess(process.as_raw_handle(), &mut code) }) {
                    Ok(()) => describe_exit(code),
                    Err(e) => format!("agent exited; its exit code is unavailable: {e}"),
                };
            log.line(&format!("Session {session}: {reason}"));
            self.delay_retry(started.elapsed());
        }
        if self.retry_at.is_some_and(|t| Instant::now() < t) {
            return;
        }
        match spawn_agent(session, job) {
            Ok(process) => {
                log.line(&format!("Session {session}: agent started"));
                self.process = Some((process, Instant::now()));
            }
            // Expected at the sign-in screen, where nobody is logged on.
            Err(e) if e.raw_os_error() == Some(ERROR_NO_TOKEN as i32) => {}
            Err(e) => {
                log.line(&format!("Session {session}: could not start agent: {e}"));
                self.delay_retry(Duration::ZERO);
            }
        }
    }

    fn delay_retry(&mut self, ran: Duration) {
        self.retry_at = Some(Instant::now() + self.backoff.next(ran));
    }
}

fn active_sessions() -> io::Result<Vec<u32>> {
    unsafe {
        let (mut list, mut count) = (null_mut(), 0);
        check(WTSEnumerateSessionsW(
            WTS_CURRENT_SERVER_HANDLE,
            0,
            1,
            &mut list,
            &mut count,
        ))?;
        let ids = std::slice::from_raw_parts(list, count as usize)
            .iter()
            .filter(|s| s.State == WTSActive)
            .map(|s| s.SessionId)
            .collect();
        WTSFreeMemory(list as _);
        Ok(ids)
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn kill_on_close_job() -> io::Result<OwnedHandle> {
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        check(SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            &info as *const _ as _,
            size_of_val(&info) as u32,
        ))?;
        Ok(job)
    }
}

/// Starts this executable as the session's user, on that user's desktop.
fn spawn_agent(session: u32, job: &OwnedHandle) -> io::Result<OwnedHandle> {
    let exe = std::env::current_exe()?;
    let exe = exe.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    let mut command = wide(&format!("\"{exe}\" agent"));
    let mut desktop = wide("winsta0\\default");
    unsafe {
        let mut token = null_mut();
        check(WTSQueryUserToken(session, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token);
        let mut env = null_mut();
        check(CreateEnvironmentBlock(&mut env, token.as_raw_handle(), 0))?;

        let mut si: STARTUPINFOW = std::mem::zeroed();
        si.cb = size_of::<STARTUPINFOW>() as u32;
        si.lpDesktop = desktop.as_mut_ptr();
        let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
        // Suspended, so that the agent is in the job before it runs.
        let created = check(CreateProcessAsUserW(
            token.as_raw_handle(),
            wide(exe).as_ptr(),
            command.as_mut_ptr(),
            null(),
            null(),
            0,
            CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
            env,
            null(),
            &si,
            &mut pi,
        ));
        DestroyEnvironmentBlock(env);
        created?;
        let process = OwnedHandle::from_raw_handle(pi.hProcess);
        let thread = OwnedHandle::from_raw_handle(pi.hThread);
        let resumed =
            check(AssignProcessToJobObject(job.as_raw_handle(), pi.hProcess)).and_then(|()| {
                if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            });
        if let Err(e) = resumed {
            // Left suspended, it would look like a healthy agent forever.
            TerminateProcess(pi.hProcess, 1);
            return Err(e);
        }
        Ok(process)
    }
}

/// Log file next to the installed executable, recreated at each start.
struct Log(Option<File>);

impl Log {
    fn open() -> Self {
        let path = std::env::current_exe().map(|p| p.with_file_name("service.log"));
        Self(path.and_then(File::create).ok())
    }

    fn line(&mut self, text: &str) {
        if let Some(file) = &mut self.0 {
            let mut t = unsafe { std::mem::zeroed() };
            unsafe { GetLocalTime(&mut t) };
            let _ = writeln!(
                file,
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {text}",
                t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows_then_resets_after_a_long_run() {
        let mut backoff = Backoff::default();
        let delays: Vec<_> = (0..7)
            .map(|_| backoff.next(Duration::from_secs(1)).as_secs())
            .collect();
        assert_eq!(delays, [0, 5, 10, 20, 40, 60, 60]);
        assert_eq!(backoff.next(Duration::from_secs(61)), Duration::ZERO);
        assert_eq!(backoff.next(Duration::ZERO), POLL);
    }

    #[test]
    fn exit_codes_are_told_apart() {
        assert!(describe_exit(EXIT_HOTKEY_TAKEN.into()).contains("in use"));
        assert!(describe_exit(EXIT_SETUP_FAILED.into()).contains("set up"));
        assert!(describe_exit(0xc000_0005).contains("0xc0000005"));
    }

    #[test]
    fn sessions_can_be_listed() {
        assert!(active_sessions().is_ok());
    }
}
