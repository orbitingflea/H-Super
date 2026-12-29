//! One writer for the internal panel. Callers publish intent, never touch the driver.
mod calibration;
mod igcl;
mod recovery;

use crate::native::registry::{self, H_SUPER_KEY};
use recovery::Request;
use std::sync::{
    mpsc::{self, Receiver, Sender},
    Mutex, OnceLock,
};
use std::time::Duration;

type Table = Vec<[f64; 3]>;
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
enum Mode {
    Native = 0,
    Srgb = 1,
    P3 = 2,
    Adobe = 3,
}

impl Mode {
    fn parse(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "native" => Ok(Self::Native),
            "srgb" => Ok(Self::Srgb),
            "p3" | "displayp3" => Ok(Self::P3),
            "adobergb" => Ok(Self::Adobe),
            _ => Err("Unknown color mode".into()),
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Native => "Native",
            Self::Srgb => "sRGB",
            Self::P3 => "DisplayP3",
            Self::Adobe => "AdobeRGB",
        }
    }
}

#[derive(Clone, Default)]
pub struct Status {
    pub mode: &'static str,
    pub supported: bool,
    pub error: Option<String>,
}

#[derive(Default)]
struct Intent {
    app: Option<Mode>,
}

enum Event {
    Changed,
    Manual,
    Profile(Option<Mode>),
    Exit(Sender<()>),
}

impl Intent {
    fn accept(&mut self, event: Event) -> Option<Sender<()>> {
        match event {
            Event::Profile(mode) => self.app = mode,
            Event::Manual => self.app = None,
            Event::Changed => (),
            Event::Exit(done) => return Some(done),
        }
        None
    }

    fn target(&self, saved: u32) -> Result<Mode, String> {
        if let Some(mode) = self.app {
            return Ok(mode);
        }
        match saved {
            0 => Ok(Mode::Native),
            1 => Ok(Mode::Srgb),
            2 => Ok(Mode::P3),
            3 => Ok(Mode::Adobe),
            _ => Err("Invalid saved color mode".into()),
        }
    }

    fn reconcile(&self, status: &mut Status) -> Result<(), String> {
        let pipe = igcl::Pipe::open()?;
        status.supported = true;
        // Earlier releases wrote Display.ColorMode during setup without touching hardware.
        // Do not infer consent to change color from that legacy recommendation.
        let mode = self.target(
            registry::try_read_hkcu_dword(H_SUPER_KEY, "Display.PanelGamut")?.unwrap_or(0),
        )?;
        let request = if mode == Mode::Native {
            Request::Native
        } else {
            let white = registry::try_read_hkcu_dword(H_SUPER_KEY, "Display.NativeWhite")?
                .unwrap_or(1)
                != 0;
            Request::Set(calibration::build(pipe.path(), mode, white, pipe.edge)?)
        };
        recovery::apply(&pipe, request)?;
        status.mode = mode.name();
        Ok(())
    }
}

static SERVICE: OnceLock<Sender<Event>> = OnceLock::new();
static STATUS: Mutex<Status> = Mutex::new(Status {
    mode: "",
    supported: false,
    error: None,
});

pub fn status() -> Status {
    STATUS.lock().unwrap().clone()
}

fn run(rx: Receiver<Event>) {
    let mut intent = Intent::default();
    let mut retry = 0;
    let mut delay = None;
    loop {
        let event = match delay {
            None => match rx.recv() {
                Ok(e) => Some(e),
                Err(_) => return,
            },
            Some(wait) => match rx.recv_timeout(wait) {
                Ok(e) => Some(e),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(_) => return,
            },
        };
        if let Some(event) = event {
            let settle = matches!(event, Event::Changed);
            if let Some(done) = intent.accept(event) {
                release();
                let _ = done.send(());
                return;
            }
            retry = 0;
            delay = Some(if settle {
                Duration::from_millis(400)
            } else {
                Duration::ZERO
            });
            continue;
        }
        let mut status = Status::default();
        status.error = intent.reconcile(&mut status).err();
        delay = if status.error.is_none() {
            None
        } else if retry < 2 {
            retry += 1;
            Some(Duration::from_secs(retry * 2))
        } else if let Err(error) = recovery::restore(Request::Fallback) {
            // Pending hardware restoration outlives the foreground profile.
            status.error = Some(error);
            Some(Duration::from_secs(30))
        } else {
            None
        };
        *STATUS.lock().unwrap() = status;
        crate::reactor::notify_refresh();
    }
}

fn send(event: Event) -> Result<(), String> {
    SERVICE
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || run(rx));
            tx
        })
        .send(event)
        .map_err(|_| "Display worker stopped".to_string())
}

pub fn changed() {
    let _ = send(Event::Changed);
}

pub fn set_color_mode(mode: &str) -> Result<(), String> {
    let mode = Mode::parse(mode)?;
    registry::write_hkcu_dword(H_SUPER_KEY, "Display.PanelGamut", Some(mode as u32))?;
    send(Event::Manual)
}

pub fn set_native_white(on: bool) -> Result<(), String> {
    registry::write_hkcu_flag(H_SUPER_KEY, "Display.NativeWhite", Some(on))?;
    send(Event::Changed)
}

pub fn profile(mode: Option<&str>) {
    // An invalid rule must not leave the previous foreground app in control.
    let _ = send(Event::Profile(mode.and_then(|s| Mode::parse(s).ok())));
}

// An absent driver, inactive panel or HDR must not trap the uninstaller.
// The recovery key survives removal and can be retried on the next launch.
pub fn release() {
    if let Err(e) = recovery::restore(Request::Native) {
        crate::maintenance::logger::warn(&format!("Color restore deferred: {e}"));
    }
}

pub fn stop() {
    if let Some(service) = SERVICE.get() {
        let (tx, rx) = mpsc::channel();
        if service.send(Event::Exit(tx)).is_ok() {
            // TerminateProcess follows immediately; never interrupt a driver write.
            let _ = rx.recv();
        }
    }
}

#[test]
fn profile_is_temporary_and_manual_selection_wins() {
    let mut intent = Intent::default();
    intent.accept(Event::Profile(Some(Mode::Adobe)));
    intent.accept(Event::Changed);
    assert_eq!(intent.target(1), Ok(Mode::Adobe));
    intent.accept(Event::Profile(None));
    assert_eq!(intent.target(1), Ok(Mode::Srgb));
    intent.accept(Event::Profile(Some(Mode::P3)));
    intent.accept(Event::Manual);
    assert_eq!(intent.target(0), Ok(Mode::Native));
    assert!(Mode::parse("invalid").is_err());
    for mode in [Mode::Native, Mode::Srgb, Mode::P3, Mode::Adobe] {
        assert_eq!(Mode::parse(mode.name()), Ok(mode));
        assert_eq!(intent.target(mode as u32), Ok(mode));
    }
}
