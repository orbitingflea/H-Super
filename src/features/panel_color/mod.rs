//! One writer for the internal panel. Callers publish intent, never touch the driver.
mod calibration;
mod igcl;
mod recovery;

use super::app_profiles::{self, AppProfileRule};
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
enum Intent {
    #[default]
    Desktop,
    Manual,
    Foreground(String),
}

enum Event {
    Changed,
    Manual,
    Foreground(Option<String>),
    Exit(Sender<()>),
}

impl Intent {
    fn accept(&mut self, event: Event) -> Option<Sender<()>> {
        match event {
            Event::Foreground(exe) => *self = exe.map(Self::Foreground).unwrap_or_default(),
            Event::Manual => *self = Self::Manual,
            Event::Changed => (),
            Event::Exit(done) => return Some(done),
        }
        None
    }

    fn target(&self, saved: u32, rules: &[AppProfileRule]) -> Result<Mode, String> {
        if let Self::Foreground(exe) = self {
            if let Some(mode) = app_profiles::find_matching_rule(rules, exe)
                .and_then(|rule| rule.color_mode.as_deref())
                .and_then(|name| Mode::parse(name).ok())
            {
                return Ok(mode);
            }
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
        // Earlier releases wrote Display.ColorMode during setup without touching hardware.
        // Do not infer consent to change color from that legacy recommendation.
        let saved = registry::try_read_hkcu_dword(H_SUPER_KEY, "Display.PanelGamut")?.unwrap_or(0);
        let rules = if matches!(self, Self::Foreground(_)) && app_profiles::is_enabled() {
            app_profiles::list_rules()
        } else {
            Vec::new()
        };
        let mode = self.target(saved, &rules)?;
        if mode == Mode::Native {
            // Releasing a table must not depend on the factory file still existing.
            let release = if matches!(self, Self::Manual) {
                Request::Native
            } else {
                Request::Fallback
            };
            recovery::apply(&pipe, pipe.current()?, release)?;
            // A readable LUT alone is not enough: the panel must also support
            // generating gamut maps (including native white and Adobe RGB).
            calibration::load(pipe.path(), mode, true, pipe.edge)?;
        } else {
            let white = registry::try_read_hkcu_dword(H_SUPER_KEY, "Display.NativeWhite")?
                .unwrap_or(1)
                != 0;
            let table = calibration::load(pipe.path(), mode, white, pipe.edge)?
                .build(mode, white, pipe.edge)?;
            let live = pipe.current()?;
            recovery::apply(&pipe, live, Request::Set(table))?;
        }
        status.supported = true;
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
    if mode != Mode::Native && !status().supported {
        return Err("Panel calibration unavailable".into());
    }
    registry::write_hkcu_dword(H_SUPER_KEY, "Display.PanelGamut", Some(mode as u32))?;
    send(Event::Manual)
}

pub fn set_native_white(on: bool) -> Result<(), String> {
    if !status().supported {
        return Err("Panel calibration unavailable".into());
    }
    registry::write_hkcu_flag(H_SUPER_KEY, "Display.NativeWhite", Some(on))?;
    send(Event::Changed)
}

pub fn foreground(exe: Option<&str>) {
    let _ = send(Event::Foreground(exe.map(str::to_owned)));
}

// An absent driver, inactive panel or HDR must not trap the uninstaller.
// The recovery key survives removal and can be retried on the next launch.
pub fn release() {
    if let Err(e) = recovery::restore(Request::Fallback) {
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
    let mut rules = vec![AppProfileRule {
        exe_name: "photo.exe".into(),
        color_mode: Some("AdobeRGB".into()),
        performance_mode: None,
        refresh_hz: None,
        turbo_mode: None,
    }];
    intent.accept(Event::Foreground(Some("photo.exe".into())));
    intent.accept(Event::Changed);
    assert_eq!(intent.target(1, &rules), Ok(Mode::Adobe));
    rules[0].color_mode = Some("p3".into());
    assert_eq!(intent.target(1, &rules), Ok(Mode::P3));
    assert_eq!(intent.target(1, &[]), Ok(Mode::Srgb));
    intent.accept(Event::Manual);
    assert_eq!(intent.target(0, &rules), Ok(Mode::Native));
    intent.accept(Event::Foreground(Some("photo.exe".into())));
    assert_eq!(intent.target(0, &rules), Ok(Mode::P3));
    intent.accept(Event::Foreground(None));
    assert_eq!(intent.target(1, &rules), Ok(Mode::Srgb));
    assert!(Mode::parse("invalid").is_err());
    for mode in [Mode::Native, Mode::Srgb, Mode::P3, Mode::Adobe] {
        assert_eq!(Mode::parse(mode.name()), Ok(mode));
        assert_eq!(intent.target(mode as u32, &[]), Ok(mode));
    }
}
