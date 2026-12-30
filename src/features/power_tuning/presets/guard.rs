use super::*;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;
const CHECK: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(60);

pub(super) fn restore(
    power: &mut impl Power,
    preset: Preset,
    temporary: bool,
) -> Result<bool, String> {
    if temporary || power.check_plan().is_err() {
        return Ok(false);
    }
    let snapshot = Snapshot::read(power)?;
    if !snapshot.supports_presets() || snapshot.matches(preset) {
        return Ok(false);
    }
    snapshot.apply(power, &snapshot.preset(preset)?, || Ok(()))?;
    Ok(true)
}

enum Outcome {
    Idle,
    Restored,
}

fn check() -> Result<Outcome, String> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let source = Source::current()?;
    let Policy::Protect(preset) = Policy::load(source)? else {
        return Ok(Outcome::Idle);
    };
    if !win32::is_active_console_session() || active_scheme() != Some(BALANCED) {
        return Ok(Outcome::Idle);
    }
    let temporary = temporary_profile(BALANCED)?;
    source.check()?;
    if restore(&mut Windows::open(BALANCED, source), preset, temporary)? {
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
                    crate::maintenance::logger::warn(&format!("Power preset guard: {error}"));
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
