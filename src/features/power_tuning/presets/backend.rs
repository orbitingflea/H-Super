use super::*;
use windows::core::{s, w};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

pub(super) trait Power {
    fn check_plan(&self) -> Result<(), String>;
    fn read(&self, setting: Setting) -> Result<u32, u32>;
    fn write(&mut self, setting: Setting, value: u32) -> Result<(), String>;
    fn activate(&mut self) -> Result<(), String>;
    fn mode(&self) -> Result<Option<Overlay>, String>;
    fn set_mode(&mut self, mode: GUID) -> Result<(), String>;
}

type GetMode = unsafe extern "system" fn(*mut GUID) -> u32;
type SetMode = unsafe extern "system" fn(*const GUID) -> u32;
type Proc = unsafe extern "system" fn() -> isize;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Overlay {
    pub id: GUID,
    pub per_source: bool,
}

impl Overlay {
    pub(super) fn new(id: GUID, per_source: bool) -> Self {
        Self {
            id: if id == BALANCED { GUID::zeroed() } else { id },
            per_source,
        }
    }
}

struct ModeApi {
    per_source_get: Option<GetMode>,
    set: SetMode,
}

pub(super) struct Windows {
    scheme: GUID,
    source: Source,
    modes: Option<ModeApi>,
}

impl Windows {
    pub(super) fn legacy_mode(source: Source) -> Option<Overlay> {
        let key = match source {
            Source::Ac => "ActiveOverlayAcPowerScheme",
            Source::Battery => "ActiveOverlayDcPowerScheme",
        };
        let value = registry::read_hklm_string(
            r"SYSTEM\CurrentControlSet\Control\Power\User\PowerSchemes",
            key,
        )?;
        let hex = value.replace('-', "");
        if hex.len() != 32 {
            return None;
        }
        Some(Overlay::new(parse_guid_hex(&hex)?, false))
    }

    pub(super) fn open(scheme: GUID, source: Source) -> Self {
        let modes = (scheme == BALANCED)
            .then(|| unsafe {
                let dll = GetModuleHandleW(w!("powrprof.dll")).ok()?;
                let (get, set) = match source {
                    Source::Ac => (
                        s!("PowerGetUserConfiguredACPowerMode"),
                        s!("PowerSetUserConfiguredACPowerMode"),
                    ),
                    Source::Battery => (
                        s!("PowerGetUserConfiguredDCPowerMode"),
                        s!("PowerSetUserConfiguredDCPowerMode"),
                    ),
                };
                let (per_source_get, write) =
                    match (GetProcAddress(dll, get), GetProcAddress(dll, set)) {
                        (Some(read), Some(write)) => {
                            (Some(std::mem::transmute::<Proc, GetMode>(read)), write)
                        }
                        _ => {
                            source.check().ok()?;
                            (
                                None,
                                GetProcAddress(dll, s!("PowerSetActiveOverlayScheme"))?,
                            )
                        }
                    };
                Some(ModeApi {
                    per_source_get,
                    set: std::mem::transmute::<Proc, SetMode>(write),
                })
            })
            .flatten();
        Self {
            scheme,
            source,
            modes,
        }
    }
}

impl Power for Windows {
    fn check_plan(&self) -> Result<(), String> {
        if active_scheme() != Some(self.scheme) {
            return Err("The active power plan changed.".into());
        }
        Ok(())
    }

    fn read(&self, setting: Setting) -> Result<u32, u32> {
        read_scheme_value_code(
            &self.scheme,
            &setting.group,
            &setting.key,
            self.source == Source::Battery,
        )
    }

    fn write(&mut self, setting: Setting, value: u32) -> Result<(), String> {
        write_scheme_setting_code(
            &self.scheme,
            &setting.group,
            &setting.key,
            self.source == Source::Battery,
            value,
        )
        .map_err(|code| format!("PowerWriteValueIndex ({:?}): {code}", setting.key))
    }

    fn activate(&mut self) -> Result<(), String> {
        commit_if_active(&self.scheme)
    }

    fn mode(&self) -> Result<Option<Overlay>, String> {
        let Some(api) = &self.modes else {
            return Ok(None);
        };
        let Some(get) = api.per_source_get else {
            return Ok(Self::legacy_mode(self.source));
        };
        let mut mode = GUID::zeroed();
        match unsafe { get(&mut mode) } {
            0 => Ok(Some(Overlay::new(mode, true))),
            code => Err(format!("Power mode read: {code}")),
        }
    }

    fn set_mode(&mut self, mode: GUID) -> Result<(), String> {
        let api = self.modes.as_ref().ok_or("Power setting unavailable.")?;
        if api.per_source_get.is_none() {
            self.source.check()?;
        }
        match unsafe { (api.set)(&mode) } {
            0 => Ok(()),
            code => Err(format!("Power mode write: {code}")),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Snapshot {
    pub mode: Option<Overlay>,
    pub values: Vec<(Setting, u32)>,
}

impl Snapshot {
    pub(super) fn read(power: &impl Power) -> Result<Self, String> {
        power.check_plan()?;
        let mode = power.mode()?;
        let mut values = Vec::new();
        for setting in SETTINGS {
            match power.read(setting) {
                Ok(value) => values.push((setting, value)),
                Err(ERROR_FILE_NOT_FOUND) => continue,
                Err(code) => {
                    return Err(format!("PowerReadValueIndex ({:?}): {code}", setting.key))
                }
            }
        }
        power.check_plan()?;
        Ok(Self { mode, values })
    }

    pub(super) fn value(&self, key: GUID) -> Option<u32> {
        self.values
            .iter()
            .find(|(s, _)| s.key == key)
            .map(|(_, v)| *v)
    }

    pub(super) fn apply(
        &self,
        power: &mut impl Power,
        target: &Self,
        commit: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if self.mode.map(|m| m.per_source) != target.mode.map(|m| m.per_source)
            || !self
                .values
                .iter()
                .map(|v| v.0)
                .eq(target.values.iter().map(|v| v.0))
        {
            return Err("Power settings differ between sources.".into());
        }
        let mut undo = Vec::new();
        let mut mode_written = false;
        let result = (|| {
            power.check_plan()?;
            for (&(setting, old), &(_, new)) in self.values.iter().zip(&target.values) {
                if new != old {
                    power.write(setting, new)?;
                    undo.push((setting, old));
                }
            }
            if !undo.is_empty() {
                power.activate()?;
            }
            if let Some(mode) = target.mode.filter(|_| self.mode != target.mode) {
                power.check_plan()?;
                power.set_mode(mode.id)?;
                mode_written = true;
            }
            if Self::read(power)? != *target {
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
            if let Some(old) = self
                .mode
                .filter(|_| mode_written && power.mode() == Ok(target.mode))
            {
                restored &= power.set_mode(old.id).is_ok();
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
