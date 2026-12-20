//! Installing and removing the service.

use crate::{APP_NAME, HOTKEY_TEXT, Result, SERVICE_NAME, util::known_folder};
use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    thread::sleep,
    time::{Duration, Instant},
};
use windows_service::{
    Error,
    service::{
        Service, ServiceAccess, ServiceAction, ServiceActionType, ServiceErrorControl,
        ServiceFailureActions, ServiceFailureResetPeriod, ServiceInfo, ServiceStartType,
        ServiceState, ServiceType,
    },
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::{
    Foundation::{ERROR_ACCESS_DENIED, ERROR_SERVICE_DOES_NOT_EXIST},
    UI::Shell::FOLDERID_ProgramFiles,
};

const EXE_NAME: &str = "screen-capture.exe";
/// New version, copied here before the running service is touched.
const STAGED_NAME: &str = "screen-capture.new.exe";
/// Previous version, kept until the new one is running.
const BACKUP_NAME: &str = "screen-capture.old.exe";
const LOG_NAME: &str = "service.log";

fn install_dir() -> Result<PathBuf> {
    Ok(known_folder(&FOLDERID_ProgramFiles)
        .ok_or("could not locate Program Files")?
        .join(SERVICE_NAME))
}

fn explain(e: Error) -> Box<dyn std::error::Error> {
    match e {
        Error::Winapi(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {
            "access denied. Run this from a terminal opened with \"Run as administrator\".".into()
        }
        Error::Winapi(e) => e.into(),
        e => e.into(),
    }
}

fn find_service(manager: &ServiceManager) -> Result<Option<Service>> {
    match manager.open_service(SERVICE_NAME, ServiceAccess::ALL_ACCESS) {
        Ok(s) => Ok(Some(s)),
        Err(Error::Winapi(e)) if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) => {
            Ok(None)
        }
        Err(e) => Err(explain(e)),
    }
}

fn state(service: &Service) -> Result<ServiceState> {
    Ok(service.query_status().map_err(explain)?.current_state)
}

fn stop(service: &Service) -> Result<()> {
    if state(service)? == ServiceState::Stopped {
        return Ok(());
    }
    service.stop().map_err(explain)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while state(service)? != ServiceState::Stopped {
        if Instant::now() > deadline {
            return Err("the running service did not stop in time".into());
        }
        sleep(Duration::from_millis(100));
    }
    Ok(())
}

/// Starts the service and waits until it reports that it is running.
fn start(service: &Service) -> Result<()> {
    service.start::<&OsStr>(&[]).map_err(explain)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match state(service)? {
            ServiceState::Running => return Ok(()),
            ServiceState::Stopped => return Err("the service stopped right after starting".into()),
            _ if Instant::now() > deadline => {
                return Err("the service did not start in time".into());
            }
            _ => sleep(Duration::from_millis(100)),
        }
    }
}

/// Retries while the just-stopped processes release their files.
fn retry<T>(mut f: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..20 {
        if let Ok(v) = f() {
            return Ok(v);
        }
        sleep(Duration::from_millis(150));
    }
    f()
}

/// Replaces the installed executable in a way that can be undone.
struct Swap {
    exe: PathBuf,
    staged: PathBuf,
    backup: PathBuf,
    applied: bool,
}

impl Swap {
    /// Copies `source` into `dir` without disturbing the installed version.
    fn stage(source: &Path, dir: &Path) -> io::Result<Self> {
        let swap = Self {
            exe: dir.join(EXE_NAME),
            staged: dir.join(STAGED_NAME),
            backup: dir.join(BACKUP_NAME),
            applied: false,
        };
        if swap.backup.exists() {
            // Left by an interrupted upgrade; it may be the only good copy.
            if swap.exe.exists() {
                fs::remove_file(&swap.backup)?;
            } else {
                fs::rename(&swap.backup, &swap.exe)?;
            }
        }
        let copied = fs::copy(source, &swap.staged).and_then(|_| {
            if fs::read(source)? == fs::read(&swap.staged)? {
                Ok(())
            } else {
                Err(io::Error::other(
                    "the copied program does not match the original",
                ))
            }
        });
        if let Err(e) = copied {
            let _ = fs::remove_file(&swap.staged);
            return Err(e);
        }
        Ok(swap)
    }

    /// Puts the staged version in place. The old one must not be running.
    fn apply(&mut self) -> io::Result<()> {
        if self.exe.exists() {
            retry(|| fs::rename(&self.exe, &self.backup))?;
        }
        self.applied = true; // from here on, `undo` has something to restore
        retry(|| fs::rename(&self.staged, &self.exe))
    }

    /// Restores the state before `stage`.
    fn undo(&self) -> io::Result<()> {
        if self.staged.exists() {
            fs::remove_file(&self.staged)?;
        }
        if !self.applied {
            Ok(())
        } else if self.backup.exists() {
            retry(|| fs::rename(&self.backup, &self.exe))
        } else if self.exe.exists() {
            retry(|| fs::remove_file(&self.exe))
        } else {
            Ok(())
        }
    }

    fn finish(&self) {
        if self.backup.exists() {
            // Harmless if it stays: the next install or uninstall removes it.
            let _ = retry(|| fs::remove_file(&self.backup));
        }
    }
}

fn configure(service: &Service) -> Result<()> {
    service
        .set_description(format!(
            "Captures a screen or a selected area with {HOTKEY_TEXT}."
        ))
        .map_err(explain)?;
    let restart = ServiceAction {
        action_type: ServiceActionType::Restart,
        delay: Duration::from_secs(5),
    };
    service
        .update_failure_actions(ServiceFailureActions {
            reset_period: ServiceFailureResetPeriod::After(Duration::from_secs(86400)),
            reboot_msg: None,
            command: None,
            actions: Some(vec![restart; 3]),
        })
        .map_err(explain)?;
    // Also restart when the service stops itself with an error.
    service
        .set_failure_actions_on_non_crash_failures(true)
        .map_err(explain)
}

pub fn install() -> Result<()> {
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )
    .map_err(explain)?;
    let existing = find_service(&manager)?;

    // The service runs as SYSTEM, so its executable must live where ordinary
    // programs cannot replace it - not in the build folder.
    let dir = install_dir()?;
    let exe = dir.join(EXE_NAME);
    let source = std::env::current_exe()?;
    fs::create_dir_all(&dir)?;
    let in_place = fs::canonicalize(&source)? == fs::canonicalize(&exe).unwrap_or_default();
    let mut swap = if in_place {
        None
    } else {
        Some(Swap::stage(&source, &dir)?)
    };

    let info = ServiceInfo {
        name: SERVICE_NAME.into(),
        display_name: APP_NAME.into(),
        service_type: ServiceType::OWN_PROCESS,
        start_type: ServiceStartType::AutoStart,
        error_control: ServiceErrorControl::Normal,
        executable_path: exe.clone(),
        launch_arguments: vec![OsString::from("service")],
        dependencies: vec![],
        account_name: None, // LocalSystem
        account_password: None,
    };

    let upgrade = existing.is_some();
    let was_running = match &existing {
        Some(service) => state(service)? != ServiceState::Stopped,
        None => false,
    };
    let mut service = existing;
    let outcome = (|| -> Result<()> {
        if let Some(service) = &service {
            stop(service)?;
        }
        if let Some(swap) = &mut swap {
            swap.apply()?;
        }
        if let Some(service) = &service {
            service.change_config(&info).map_err(explain)?;
        } else {
            service = Some(
                manager
                    .create_service(&info, ServiceAccess::ALL_ACCESS)
                    .map_err(explain)?,
            );
        }
        let service = service.as_ref().expect("opened or created above");
        configure(service)?;
        start(service)
    })();

    if let Err(error) = outcome {
        let undone = roll_back(service.as_ref(), swap.as_ref(), upgrade, was_running);
        let note = match undone {
            Ok(()) if upgrade => "The previous version was restored.".to_string(),
            Ok(()) => "The changes were undone.".to_string(),
            Err(e) => format!("Undoing the changes also failed: {e}"),
        };
        return Err(format!("{error}\n{note}").into());
    }
    if let Some(swap) = &swap {
        swap.finish();
    }
    println!(
        "Installed to {} and started.\nPress {HOTKEY_TEXT} to capture.",
        exe.display()
    );
    Ok(())
}

/// Returns to the state before a failed `install`.
///
/// The service settings need no restoring: they are the same in every version.
fn roll_back(
    service: Option<&Service>,
    swap: Option<&Swap>,
    upgrade: bool,
    was_running: bool,
) -> Result<()> {
    if let Some(service) = service {
        stop(service)?;
        if !upgrade {
            service.delete().map_err(explain)?;
        }
    }
    if let Some(swap) = swap {
        swap.undo()?;
    }
    match service {
        Some(service) if was_running => start(service),
        _ => Ok(()),
    }
}

pub fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(explain)?;
    match find_service(&manager)? {
        Some(service) => {
            stop(&service)?;
            service.delete().map_err(explain)?;
            println!("Service removed.");
        }
        None => println!("The service is not installed."),
    }
    let dir = install_dir()?;
    if !dir.exists() {
        return Ok(());
    }
    if std::env::current_exe()?.starts_with(&dir) {
        println!(
            "Delete {} to finish; it holds this running program.",
            dir.display()
        );
        return Ok(());
    }
    let others = remove_files(&dir)?;
    if !others.is_empty() {
        println!(
            "Kept {} because it holds files this program did not create:",
            dir.display()
        );
        for path in others {
            println!("  {}", path.display());
        }
    }
    Ok(())
}

/// Deletes the installed files, and the folder if that empties it.
/// Returns anything else found there, which is left alone.
fn remove_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut failed = Vec::new();
    for name in [EXE_NAME, STAGED_NAME, BACKUP_NAME, LOG_NAME] {
        let file = dir.join(name);
        if !file.exists() {
            continue;
        }
        if let Err(e) = retry(|| fs::remove_file(&file)) {
            failed.push(format!("\n  {}: {e}", file.display()));
        }
    }
    if !failed.is_empty() {
        return Err(format!("these files could not be deleted:{}", failed.concat()).into());
    }
    let others = fs::read_dir(dir)?
        .map(|entry| Ok(entry?.path()))
        .collect::<io::Result<Vec<_>>>()?;
    if others.is_empty() {
        fs::remove_dir(dir)?;
    }
    Ok(others)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::TempDir;

    /// A folder with version "new" ready to install and, optionally, "old" installed.
    fn setup(name: &str, old: bool) -> (TempDir, PathBuf, PathBuf) {
        let temp = TempDir::new(name);
        let (source, dir) = (temp.0.join("source.exe"), temp.0.join("installed"));
        fs::create_dir(&dir).unwrap();
        fs::write(&source, "new").unwrap();
        if old {
            fs::write(dir.join(EXE_NAME), "old").unwrap();
        }
        (temp, source, dir)
    }

    fn files(dir: &Path) -> Vec<(String, String)> {
        let mut v: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| {
                let name = e.file_name().into_string().unwrap();
                (name, fs::read_to_string(e.path()).unwrap())
            })
            .collect();
        v.sort();
        v
    }

    fn only(text: &str) -> Vec<(String, String)> {
        vec![(EXE_NAME.into(), text.into())]
    }

    #[test]
    fn upgrade_replaces_the_old_version() {
        let (_temp, source, dir) = setup("swap-upgrade", true);
        let mut swap = Swap::stage(&source, &dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join(EXE_NAME)).unwrap(), "old");
        swap.apply().unwrap();
        swap.finish();
        assert_eq!(files(&dir), only("new"));
    }

    #[test]
    fn undo_restores_the_old_version() {
        let (_temp, source, dir) = setup("swap-undo", true);
        Swap::stage(&source, &dir).unwrap().undo().unwrap();
        assert_eq!(files(&dir), only("old"));
        let mut swap = Swap::stage(&source, &dir).unwrap();
        swap.apply().unwrap();
        swap.undo().unwrap();
        assert_eq!(files(&dir), only("old"));
    }

    #[test]
    fn undo_of_a_first_install_leaves_nothing() {
        let (_temp, source, dir) = setup("swap-first", false);
        let mut swap = Swap::stage(&source, &dir).unwrap();
        swap.apply().unwrap();
        swap.undo().unwrap();
        assert!(files(&dir).is_empty());
    }

    #[test]
    fn undo_works_when_the_new_version_cannot_be_moved_in() {
        let (_temp, source, dir) = setup("swap-half", true);
        let mut swap = Swap::stage(&source, &dir).unwrap();
        fs::remove_file(&swap.staged).unwrap();
        assert!(swap.apply().is_err());
        swap.undo().unwrap();
        assert_eq!(files(&dir), only("old"));
    }

    #[test]
    fn failed_staging_leaves_the_old_version() {
        let (temp, _, dir) = setup("swap-stage", true);
        assert!(Swap::stage(&temp.0.join("missing.exe"), &dir).is_err());
        assert_eq!(files(&dir), only("old"));
    }

    #[test]
    fn interrupted_upgrade_is_recovered() {
        let (_temp, source, dir) = setup("swap-interrupted", false);
        fs::write(dir.join(BACKUP_NAME), "old").unwrap();
        Swap::stage(&source, &dir).unwrap().undo().unwrap();
        assert_eq!(files(&dir), only("old"));
    }

    #[test]
    fn uninstall_keeps_unknown_files() {
        let (_temp, _, dir) = setup("remove", true);
        let other = dir.join("notes.txt");
        fs::write(&other, "mine").unwrap();
        assert_eq!(remove_files(&dir).unwrap(), std::slice::from_ref(&other));
        assert!(!dir.join(EXE_NAME).exists());
        fs::remove_file(other).unwrap();
        assert!(remove_files(&dir).unwrap().is_empty());
        assert!(!dir.exists());
    }
}
