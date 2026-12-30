use super::*;
pub mod guard;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

pub(super) const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);
const BOOST_POLICY: GUID = GUID::from_u128(0x45bcc044_d885_43e2_8605_ee0ec6e96b59);
const MIN_CORES: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318583);
const MIN_CORES1: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318584);
const PCI: GUID = GUID::from_u128(0x501a4d13_42af_4429_9fd1_a8218c268e20);
const ASPM: GUID = GUID::from_u128(0xee12f906_d277_404b_b6da_e5fa1a576df5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Preset {
    Saver,
    Light,
    Cpu,
    Gpu,
}

impl Preset {
    pub const ALL: [Self; 4] = [Self::Saver, Self::Light, Self::Cpu, Self::Gpu];

    pub fn id(self) -> &'static str {
        match self {
            Self::Saver => "saver",
            Self::Light => "light",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Saver => "Power saver",
            Self::Light => "Light boost",
            Self::Cpu => "Max CPU",
            Self::Gpu => "Max GPU",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Saver => "Disable boost and favor graphics power savings.",
            Self::Light => "Limit CPU boost to 2800 MHz and prioritize integrated graphics.",
            Self::Cpu => "Allow unrestricted CPU boost with best performance.",
            Self::Gpu => "Disable CPU boost to leave more power for integrated graphics.",
        }
    }

    fn mode(self) -> GUID {
        match self {
            Self::Saver => EFFICIENCY,
            Self::Light | Self::Gpu => GUID::zeroed(),
            Self::Cpu => PERFORMANCE,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Setting {
    group: GUID,
    key: GUID,
    targets: [u32; 4],
}

impl Setting {
    const fn new(group: GUID, key: GUID, saver: u32, light: u32, cpu: u32, gpu: u32) -> Self {
        Self {
            group,
            key,
            targets: [saver, light, cpu, gpu],
        }
    }

    fn target(self, preset: Preset) -> u32 {
        self.targets[preset as usize]
    }
}

const SETTINGS: [Setting; 10] = [
    Setting::new(SUB_PROCESSOR, PERFBOOSTMODE, 0, 3, 2, 0),
    Setting::new(SUB_PROCESSOR, BOOST_POLICY, 60, 35, 100, 60),
    Setting::new(SUB_PROCESSOR, PROCFREQMAX, 0, 2800, 0, 0),
    Setting::new(SUB_PROCESSOR, PROCFREQMAX1, 0, 2800, 0, 0),
    Setting::new(SUB_PROCESSOR, PROCFREQMAX2, 0, 2800, 0, 0),
    Setting::new(SUB_PROCESSOR, MIN_CORES, 10, 100, 100, 100),
    Setting::new(SUB_PROCESSOR, MIN_CORES1, 10, 100, 100, 100),
    Setting::new(PCI, ASPM, 2, 0, 0, 0),
    Setting::new(SUB_INTEL_GRAPHICS, INTEL_GRAPHICS_PLAN, 0, 2, 2, 2),
    Setting::new(
        SUB_SWITCHABLE_GRAPHICS,
        SWITCHABLE_GRAPHICS_SETTING,
        0,
        3,
        3,
        3,
    ),
];

trait AcPower {
    fn check_plan(&self) -> Result<(), String>;
    fn read(&self, setting: Setting) -> Result<u32, u32>;
    fn write(&mut self, setting: Setting, value: u32) -> Result<(), String>;
    fn activate(&mut self) -> Result<(), String>;
    fn mode(&self) -> Result<GUID, String>;
    fn set_mode(&mut self, mode: GUID) -> Result<(), String>;
}

type GetMode = unsafe extern "system" fn(*mut GUID) -> u32;
type SetMode = unsafe extern "system" fn(*const GUID) -> u32;
type Proc = unsafe extern "system" fn() -> isize;

struct Windows {
    get: GetMode,
    set: SetMode,
}

impl Windows {
    fn open() -> Result<Self, String> {
        let unsupported = "AC presets require Windows 11 with separate AC power modes.";
        unsafe {
            let dll = GetModuleHandleW(w!("powrprof.dll")).map_err(|_| unsupported)?;
            let get =
                GetProcAddress(dll, s!("PowerGetUserConfiguredACPowerMode")).ok_or(unsupported)?;
            let set =
                GetProcAddress(dll, s!("PowerSetUserConfiguredACPowerMode")).ok_or(unsupported)?;
            Ok(Self {
                get: std::mem::transmute::<Proc, GetMode>(get),
                set: std::mem::transmute::<Proc, SetMode>(set),
            })
        }
    }
}

impl AcPower for Windows {
    fn check_plan(&self) -> Result<(), String> {
        if active_scheme() != Some(BALANCED) {
            return Err("Select the Balanced power plan in Windows first.".into());
        }
        Ok(())
    }

    fn read(&self, setting: Setting) -> Result<u32, u32> {
        read_scheme_value_code(&BALANCED, &setting.group, &setting.key, false)
    }

    fn write(&mut self, setting: Setting, value: u32) -> Result<(), String> {
        write_scheme_setting_code(&BALANCED, &setting.group, &setting.key, false, value)
            .map_err(|code| format!("PowerWriteACValueIndex ({:?}): {code}", setting.key))
    }

    fn activate(&mut self) -> Result<(), String> {
        commit_if_active(&BALANCED)
    }

    fn mode(&self) -> Result<GUID, String> {
        let mut mode = GUID::zeroed();
        match unsafe { (self.get)(&mut mode) } {
            0 => Ok(mode),
            code => Err(format!("PowerGetUserConfiguredACPowerMode: {code}")),
        }
    }

    fn set_mode(&mut self, mode: GUID) -> Result<(), String> {
        match unsafe { (self.set)(&mode) } {
            0 => Ok(()),
            code => Err(format!("PowerSetUserConfiguredACPowerMode: {code}")),
        }
    }
}

#[derive(Debug, PartialEq)]
struct Snapshot {
    mode: GUID,
    values: Vec<(Setting, u32)>,
}

impl Snapshot {
    fn read(power: &impl AcPower) -> Result<Self, String> {
        power.check_plan()?;
        let mode = power.mode()?;
        let mut values = Vec::new();
        for setting in SETTINGS {
            match power.read(setting) {
                Ok(value) => values.push((setting, value)),
                Err(ERROR_FILE_NOT_FOUND)
                    if matches!(
                        setting.key,
                        PROCFREQMAX1
                            | PROCFREQMAX2
                            | MIN_CORES1
                            | INTEL_GRAPHICS_PLAN
                            | SWITCHABLE_GRAPHICS_SETTING
                    ) =>
                {
                    continue;
                }
                Err(code) => {
                    return Err(format!("PowerReadACValueIndex ({:?}): {code}", setting.key))
                }
            }
        }
        if !values
            .iter()
            .any(|(s, _)| matches!(s.key, INTEL_GRAPHICS_PLAN | SWITCHABLE_GRAPHICS_SETTING))
        {
            return Err("No supported integrated graphics power plan.".into());
        }
        power.check_plan()?;
        Ok(Self { mode, values })
    }

    fn matches(&self, preset: Preset) -> bool {
        self.mode == preset.mode() && self.values.iter().all(|(s, v)| *v == s.target(preset))
    }

    fn apply(
        &self,
        power: &mut impl AcPower,
        preset: Preset,
        commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.matches(preset) {
            return commit();
        }
        let mut undo = Vec::new();
        let mut mode_written = false;
        let result = (|| {
            power.check_plan()?;
            for &(setting, old) in &self.values {
                let new = setting.target(preset);
                if new != old {
                    power.write(setting, new)?;
                    undo.push((setting, old));
                }
            }
            if !undo.is_empty() {
                power.activate()?;
            }
            if self.mode != preset.mode() {
                power.check_plan()?;
                power.set_mode(preset.mode())?;
                mode_written = true;
            }
            let after = Self::read(power)?;
            if !after
                .values
                .iter()
                .map(|v| v.0)
                .eq(self.values.iter().map(|v| v.0))
                || !after.matches(preset)
            {
                return Err("Windows did not retain the requested power settings.".to_string());
            }
            commit()
        })();
        if let Err(error) = result {
            let mut restored = true;
            for &(setting, old) in &undo {
                restored &= power.write(setting, old).is_ok();
            }
            if !undo.is_empty() {
                restored &= power.activate().is_ok();
            }
            if mode_written && power.check_plan().is_ok() && power.mode() == Ok(preset.mode()) {
                restored &= power.set_mode(self.mode).is_ok();
            }
            if !restored || Self::read(power).as_ref() != Ok(self) {
                return Err(
                    "Preset failed. Check your power settings; rollback could not be verified."
                        .into(),
                );
            }
            return Err(error);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Available {
    pub selected: Option<Preset>,
}

fn probe(power: &impl AcPower) -> Option<Available> {
    let snapshot = Snapshot::read(power).ok()?;
    Some(Available {
        selected: Preset::ALL.into_iter().find(|&p| snapshot.matches(p)),
    })
}

pub fn available() -> Option<Available> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    probe(&Windows::open().ok()?)
}

fn temporary_profile() -> Result<bool, String> {
    let scheme = guid_to_hex(&BALANCED);
    let (coord, _) = load_turbo_coordinator(&scheme)?;
    Ok(coord.has_any_overlay() || coord.baselines.contains_key(&scheme))
}

pub fn apply(preset: Preset) -> Result<(), String> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut power = Windows::open()?;
    let snapshot = Snapshot::read(&power)?;
    if temporary_profile()? {
        return Err("Wait for the temporary Turbo profile to finish.".into());
    }
    let guarded = guard::target()?;
    snapshot.apply(&mut power, preset, || {
        if guarded.is_some() && guarded != Some(preset) {
            guard::save(Some(preset))?;
        }
        Ok(())
    })
}

pub fn set_windows_mode(mode: &str) -> Result<(), String> {
    let _guard = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    win32::set_power_overlay_mode(mode)?;
    if win32::get_power_state().plugged_in {
        guard::manual_ac_change()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
