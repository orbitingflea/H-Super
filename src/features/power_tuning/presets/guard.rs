use super::*;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

pub const KEY: &str = "Power.GuardedPreset";
pub const OFF: &str = "off";
const CHECK: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(60);

pub fn parse(value: &str) -> Result<Option<Preset>, String> {
    if value == OFF {
        return Ok(None);
    }
    Preset::ALL
        .into_iter()
        .find(|p| p.id() == value)
        .map(Some)
        .ok_or_else(|| format!("Invalid {KEY}"))
}

pub fn target() -> Result<Option<Preset>, String> {
    Ok(registry::try_read_hkcu_string(H_SUPER_KEY, KEY)?.and_then(|s| parse(&s).ok().flatten()))
}

pub fn import(value: &str) -> Result<(), String> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    save(parse(value)?)
}

pub(super) fn save(preset: Option<Preset>) -> Result<(), String> {
    registry::write_hkcu_string(H_SUPER_KEY, KEY, Some(preset.map_or(OFF, Preset::id)))?;
    if let Some(worker) = WORKER.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = worker.wake.send(());
    }
    Ok(())
}

pub fn set(preset: Option<Preset>) -> Result<(), String> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(preset) = preset {
        if probe(&Windows::open()?).and_then(|p| p.selected) != Some(preset) {
            return Err("Select an AC preset before enabling protection.".into());
        }
    }
    save(preset)
}

pub(in crate::features::power_tuning) fn manual_ac_change() -> Result<(), String> {
    if target()?.is_some() {
        save(None)?;
    }
    Ok(())
}

pub(super) fn restore(
    power: &mut impl AcPower,
    preset: Preset,
    temporary: bool,
) -> Result<bool, String> {
    if temporary || power.check_plan().is_err() {
        return Ok(false);
    }
    let snapshot = Snapshot::read(power)?;
    if snapshot.matches(preset) {
        return Ok(false);
    }
    snapshot.apply(power, preset, || Ok(()))?;
    Ok(true)
}

enum Outcome {
    Disabled,
    Idle,
    Restored,
}

fn check() -> Result<Outcome, String> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(preset) = target()? else {
        return Ok(Outcome::Disabled);
    };
    let mut status = SYSTEM_POWER_STATUS::default();
    if !win32::is_active_console_session()
        || unsafe { GetSystemPowerStatus(&mut status) }.is_err()
        || status.ACLineStatus != 1
    {
        return Ok(Outcome::Idle);
    }
    if restore(&mut Windows::open()?, preset, temporary_profile()?)? {
        Ok(Outcome::Restored)
    } else {
        Ok(Outcome::Idle)
    }
}

struct Worker {
    wake: Sender<()>,
    handle: JoinHandle<()>,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

pub fn start() {
    let mut worker = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let (wake, events) = channel();
    let handle = thread::spawn(move || {
        let mut consecutive = 0;
        loop {
            let delay = match check() {
                Ok(Outcome::Disabled) => {
                    consecutive = 0;
                    if events.recv().is_err() {
                        break;
                    }
                    continue;
                }
                Ok(Outcome::Idle) => {
                    consecutive = 0;
                    CHECK
                }
                Ok(Outcome::Restored) => {
                    crate::reactor::notify_refresh();
                    consecutive += 1;
                    if consecutive >= 3 {
                        RETRY
                    } else {
                        CHECK
                    }
                }
                Err(error) => {
                    crate::maintenance::logger::warn(&format!("AC preset guard: {error}"));
                    RETRY
                }
            };
            if events.recv_timeout(delay) == Err(RecvTimeoutError::Disconnected) {
                break;
            }
        }
    });
    *worker = Some(Worker { wake, handle });
}

pub fn stop() {
    let worker = WORKER.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(Worker { wake, handle }) = worker {
        drop(wake);
        let _ = handle.join();
    }
}
