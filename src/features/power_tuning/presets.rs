use super::*;
mod backend;
pub mod guard;
use backend::{Overlay, Power, Snapshot, Windows};

pub(super) const BALANCED: GUID = GUID::from_u128(0x381b4222_f694_41f0_9685_ff5bb260df2e);
const EFFICIENCY: GUID = GUID::from_u128(0x961cc777_2547_4f9d_8174_7d86181b8a7a);
const PERFORMANCE: GUID = GUID::from_u128(0xded574b5_45a0_4f42_8737_46345c09c238);
const BOOST_POLICY: GUID = GUID::from_u128(0x45bcc044_d885_43e2_8605_ee0ec6e96b59);
const MIN_CORES: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318583);
const MIN_CORES1: GUID = GUID::from_u128(0x0cc5b647_c1df_4637_891a_dec35c318584);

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

    pub fn label(selection: Option<Self>) -> &'static str {
        match selection {
            None => "Custom§power",
            Some(Self::Saver) => "Power saver",
            Some(Self::Light) => "Light boost",
            Some(Self::Cpu) => "Max CPU",
            Some(Self::Gpu) => "Max GPU",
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Source {
    Ac,
    Battery,
}

impl Source {
    pub fn current() -> Result<Self, String> {
        use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        let mut status = SYSTEM_POWER_STATUS::default();
        unsafe { GetSystemPowerStatus(&mut status) }.map_err(|e| e.to_string())?;
        match status.ACLineStatus {
            0 => Ok(Self::Battery),
            1 => Ok(Self::Ac),
            _ => Err("Power source unavailable.".into()),
        }
    }

    fn check(self) -> Result<(), String> {
        if Self::current()? != self {
            return Err("Power source changed. Try again.".into());
        }
        Ok(())
    }

    fn other(self) -> Self {
        match self {
            Self::Ac => Self::Battery,
            Self::Battery => Self::Ac,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Ac => AC_KEY,
            Self::Battery => DC_KEY,
        }
    }
}

pub const AC_KEY: &str = "Power.GuardedPreset";
pub const DC_KEY: &str = "Power.BatteryPreset";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Policy {
    Detect,
    Custom,
    Protect(Preset),
}

impl Policy {
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "custom" => Ok(Self::Custom),
            "off" => Ok(Self::Detect),
            id => Preset::ALL
                .into_iter()
                .find(|p| p.id() == id)
                .map(Self::Protect)
                .ok_or_else(|| "Invalid power preset".into()),
        }
    }

    fn load(source: Source) -> Result<Self, String> {
        registry::try_read_hkcu_string(H_SUPER_KEY, source.key())?
            .as_deref()
            .map(Self::parse)
            .unwrap_or(Ok(Self::Detect))
    }

    fn save(self, source: Source) -> Result<(), String> {
        let value = match self {
            Self::Custom => "custom",
            Self::Detect => "off",
            Self::Protect(p) => p.id(),
        };
        registry::write_hkcu_string(H_SUPER_KEY, source.key(), Some(value))
    }
}

pub fn import(source: Source, value: &str) -> Result<(), String> {
    let _lock = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    Policy::parse(value)?.save(source)
}

pub fn disable_protection() -> Result<(), String> {
    let _lock = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    for source in [Source::Ac, Source::Battery] {
        if matches!(Policy::load(source)?, Policy::Protect(_)) {
            Policy::Detect.save(source)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Current {
    pub source: Source,
    pub selected: Option<Preset>,
    pub protected: bool,
    pub supports_presets: bool,
    pub windows: Option<&'static str>,
    pub turbo: Option<&'static str>,
    pub graphics: Option<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change<'a> {
    Select(Preset),
    Custom,
    Unprotect,
    Sync,
    BatteryPcieSavings,
    Windows(&'a str),
    Turbo(&'a str),
    Graphics(&'a str),
}

impl Change<'_> {
    fn destination(self, source: Source) -> Source {
        match self {
            Self::Sync => source.other(),
            Self::BatteryPcieSavings => Source::Battery,
            _ => source,
        }
    }
}

impl Snapshot {
    fn supports_presets(&self) -> bool {
        self.mode.is_some_and(|m| m.per_source)
            && [PERFBOOSTMODE, PROCFREQMAX, BOOST_POLICY, MIN_CORES, ASPM]
                .into_iter()
                .all(|k| self.value(k).is_some())
            && (self.value(INTEL_GRAPHICS_PLAN).is_some()
                || self.value(SWITCHABLE_GRAPHICS_SETTING).is_some())
    }

    fn matches(&self, preset: Preset) -> bool {
        self.mode.is_some_and(|m| m.id == preset.mode())
            && self.values.iter().all(|(s, v)| *v == s.target(preset))
    }

    fn current(&self, source: Source, policy: Policy) -> Current {
        let supports_presets = self.supports_presets();
        let selected = match policy {
            Policy::Protect(p) if supports_presets => Some(p),
            Policy::Detect if supports_presets => {
                Preset::ALL.into_iter().find(|&p| self.matches(p))
            }
            _ => None,
        };
        let intel = self.value(INTEL_GRAPHICS_PLAN);
        let amd = self.value(SWITCHABLE_GRAPHICS_SETTING);
        Current {
            source,
            selected,
            protected: matches!(policy, Policy::Protect(_)),
            supports_presets,
            windows: self.mode.map(|mode| match mode.id {
                EFFICIENCY => "Efficiency",
                PERFORMANCE => "Performance",
                _ if mode.id == GUID::zeroed() => "Balanced",
                _ => "Other",
            }),
            turbo: self
                .value(PERFBOOSTMODE)
                .zip(self.value(PROCFREQMAX))
                .map(|(boost, cap)| {
                    decode_turbo_mode(
                        boost,
                        effective_freq_cap(
                            cap,
                            &[self.value(PROCFREQMAX1), self.value(PROCFREQMAX2)],
                        ),
                    )
                }),
            graphics: intel.or(amd).map(|_| decode_igpu_mode(intel, amd)),
        }
    }

    fn preset(&self, preset: Preset) -> Result<Self, String> {
        if !self.supports_presets() {
            return Err(
                "Protection paused. The Balanced plan and supported hardware are required.".into(),
            );
        }
        Ok(Self {
            mode: Some(Overlay {
                id: preset.mode(),
                per_source: true,
            }),
            values: self
                .values
                .iter()
                .map(|&(s, _)| (s, s.target(preset)))
                .collect(),
        })
    }

    fn set_turbo(&mut self, side: TurboSide) {
        for (s, v) in &mut self.values {
            *v = match s.key {
                PERFBOOSTMODE => side.boost,
                PROCFREQMAX => side.freq_c0,
                PROCFREQMAX1 => side.freq_c1.unwrap_or(*v),
                PROCFREQMAX2 => side.freq_c2.unwrap_or(*v),
                _ => continue,
            };
        }
    }

    fn edit(&mut self, change: Change<'_>) -> Result<Policy, String> {
        match change {
            Change::Select(p) => {
                *self = self.preset(p)?;
                return Ok(Policy::Protect(p));
            }
            Change::BatteryPcieSavings => {
                let (_, value) = self
                    .values
                    .iter_mut()
                    .find(|(s, _)| s.key == ASPM)
                    .ok_or("Power setting unavailable.")?;
                *value = 2;
            }
            Change::Windows(mode) => {
                self.mode.as_mut().ok_or("Power setting unavailable.")?.id = match mode {
                    "Efficiency" => EFFICIENCY,
                    "Balanced" => GUID::zeroed(),
                    "Performance" => PERFORMANCE,
                    _ => return Err("Invalid Windows power mode".into()),
                };
            }
            Change::Graphics(mode)
                if self.value(INTEL_GRAPHICS_PLAN).is_some()
                    || self.value(SWITCHABLE_GRAPHICS_SETTING).is_some() =>
            {
                let (intel, amd) = encode_igpu_mode(mode)?;
                for (s, v) in &mut self.values {
                    match s.key {
                        INTEL_GRAPHICS_PLAN => *v = intel,
                        SWITCHABLE_GRAPHICS_SETTING => *v = amd,
                        _ => (),
                    }
                }
            }
            Change::Turbo(mode)
                if self.value(PERFBOOSTMODE).is_some() && self.value(PROCFREQMAX).is_some() =>
            {
                self.set_turbo(encode_turbo_mode(mode)?.into());
            }
            _ => return Err("Power setting unavailable.".into()),
        }
        Ok(Policy::Custom)
    }
}

pub fn current() -> Option<Current> {
    let _lock = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let source = Source::current().ok()?;
    let scheme = active_scheme()?;
    let mut snapshot = Snapshot::read(&Windows::open(scheme, source)).ok()?;
    let id = guid_to_hex(&scheme);
    let (coord, _) = load_turbo_coordinator(&id).ok()?;
    if let Some(&(ac, dc)) = coord.baselines.get(&id) {
        let base = if source == Source::Ac { ac } else { dc };
        snapshot.set_turbo(base);
    }
    let policy = Policy::load(source).ok()?;
    source.check().ok()?;
    Some(snapshot.current(source, policy))
}

fn temporary_profile(scheme: GUID) -> Result<bool, String> {
    let scheme = guid_to_hex(&scheme);
    let (coord, _) = load_turbo_coordinator(&scheme)?;
    Ok(coord.app_profile_override.is_some() || coord.baselines.contains_key(&scheme))
}

pub fn change(source: Source, change: Change<'_>) -> Result<(), String> {
    let _lock = TURBO_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    source.check()?;
    let scheme = active_scheme().ok_or("Could not read active power scheme")?;
    match change {
        Change::Custom => return Policy::Custom.save(source),
        Change::Unprotect => return Policy::Detect.save(source),
        _ => (),
    }
    if temporary_profile(scheme)? {
        return Err("Wait for the temporary Turbo profile to finish.".into());
    }
    let destination = change.destination(source);
    let mut writer = Windows::open(scheme, destination);
    let original = Snapshot::read(&writer)?;
    let (target, policy) = if change == Change::Sync {
        let before = Snapshot::read(&Windows::open(scheme, source))?;
        if !before.supports_presets() || !original.supports_presets() {
            return Err("Power setting unavailable.".into());
        }
        let policy = Policy::load(source)?;
        let target = match policy {
            Policy::Protect(p) => before.preset(p)?,
            _ => before,
        };
        (target, policy)
    } else {
        let mut target = original.clone();
        let policy = target.edit(change)?;
        (target, policy)
    };
    source.check()?;
    original.apply(&mut writer, &target, || {
        source.check()?;
        if scheme == BALANCED {
            policy.save(destination)?;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests;
