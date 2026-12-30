use super::*;

#[derive(Default)]
struct Plan {
    values: BTreeMap<u128, Result<u32, u32>>,
    mode: GUID,
    writes: Vec<GUID>,
    commits: usize,
    failure: Option<GUID>,
    reject_mode: bool,
    inactive: bool,
}

impl Plan {
    fn new() -> Self {
        Self {
            values: SETTINGS
                .iter()
                .enumerate()
                .map(|(i, s)| (s.key.to_u128(), Ok(10 + i as u32)))
                .collect(),
            ..Self::default()
        }
    }

    fn apply(&mut self, preset: Preset) -> Result<(), String> {
        Snapshot::read(self)?.apply(self, preset, || Ok(()))
    }
}

impl AcPower for Plan {
    fn check_plan(&self) -> Result<(), String> {
        if self.inactive {
            Err("another plan".into())
        } else {
            Ok(())
        }
    }
    fn read(&self, s: Setting) -> Result<u32, u32> {
        self.values
            .get(&s.key.to_u128())
            .copied()
            .unwrap_or(Err(ERROR_FILE_NOT_FOUND))
    }
    fn write(&mut self, s: Setting, value: u32) -> Result<(), String> {
        if self.failure == Some(s.key) {
            return Err("write".into());
        }
        self.writes.push(s.key);
        self.values.insert(s.key.to_u128(), Ok(value));
        Ok(())
    }
    fn activate(&mut self) -> Result<(), String> {
        self.commits += 1;
        self.check_plan()
    }
    fn mode(&self) -> Result<GUID, String> {
        Ok(self.mode)
    }
    fn set_mode(&mut self, mode: GUID) -> Result<(), String> {
        if !self.reject_mode {
            self.mode = mode;
        }
        Ok(())
    }
}

#[test]
fn switches_all_presets_and_reads_back_only_exact_matches() {
    let mut plan = Plan::new();
    for (preset, mode, expected) in [
        (
            Preset::Light,
            GUID::zeroed(),
            [3, 35, 2800, 2800, 2800, 100, 100, 0, 2, 3],
        ),
        (
            Preset::Cpu,
            PERFORMANCE,
            [2, 100, 0, 0, 0, 100, 100, 0, 2, 3],
        ),
        (
            Preset::Gpu,
            GUID::zeroed(),
            [0, 60, 0, 0, 0, 100, 100, 0, 2, 3],
        ),
        (Preset::Saver, EFFICIENCY, [0, 60, 0, 0, 0, 10, 10, 2, 0, 0]),
    ] {
        plan.apply(preset).unwrap();
        assert_eq!(plan.mode, mode);
        assert_eq!(SETTINGS.map(|s| plan.read(s).unwrap()), expected);
        let current = Snapshot::read(&plan).unwrap();
        assert_eq!(
            Preset::ALL
                .into_iter()
                .filter(|&p| current.matches(p))
                .collect::<Vec<_>>(),
            [preset]
        );
        plan.writes.clear();
        plan.apply(preset).unwrap();
        assert!(plan.writes.is_empty());
    }
    assert_eq!(plan.commits, 4);
}

#[test]
fn skips_only_absent_optional_settings() {
    let mut plan = Plan::new();
    assert_eq!(probe(&plan).unwrap().selected, None);
    for key in [PROCFREQMAX1, PROCFREQMAX2, MIN_CORES1, INTEL_GRAPHICS_PLAN] {
        plan.values.remove(&key.to_u128());
    }
    plan.apply(Preset::Light).unwrap();
    assert_eq!(probe(&plan).unwrap().selected, Some(Preset::Light));
    assert_eq!(plan.writes.len(), 6);
    plan.writes.clear();
    plan.values.insert(PROCFREQMAX2.to_u128(), Err(5));
    assert!(plan.apply(Preset::Cpu).is_err());
    plan.values.remove(&PROCFREQMAX2.to_u128());
    plan.values.remove(&SWITCHABLE_GRAPHICS_SETTING.to_u128());
    assert!(probe(&plan).is_none());
    assert!(plan.apply(Preset::Cpu).is_err());
    assert!(plan.writes.is_empty());
}

#[test]
fn restores_asymmetric_settings_after_partial_write_or_ignored_mode_change() {
    let mut plan = Plan::new();
    let before = Snapshot::read(&plan).unwrap();
    plan.failure = Some(ASPM);
    assert!(plan.apply(Preset::Light).is_err());
    assert_eq!(Snapshot::read(&plan).unwrap(), before);
    plan.failure = None;
    plan.reject_mode = true;
    assert!(plan.apply(Preset::Cpu).is_err());
    assert_eq!(Snapshot::read(&plan).unwrap(), before);
    plan.inactive = true;
    plan.writes.clear();
    assert!(plan.apply(Preset::Light).is_err());
    assert!(plan.writes.is_empty());
}

#[test]
fn battery_auto_saver_keeps_the_ac_selection_but_defers_guard_writes() {
    let mut plan = Plan::new();
    plan.apply(Preset::Light).unwrap();
    let mut coord = TurboCoordinator {
        auto_saver_active: true,
        auto_saver_disable_turbo: true,
        ..Default::default()
    };
    let ac = TurboSide::uniform(3, 2800);
    coord.ensure_baseline("balanced", ac, TurboSide::uniform(2, 0));
    let (effective_ac, effective_dc) = coord.effective_for("balanced").unwrap();
    assert_eq!(effective_ac, ac);
    assert_eq!(effective_dc.boost, 0);
    assert_eq!(probe(&plan).unwrap().selected, Some(Preset::Light));
    plan.writes.clear();
    plan.mode = PERFORMANCE;
    assert!(!guard::restore(&mut plan, Preset::Light, coord.has_any_overlay()).unwrap());
    assert_eq!(plan.mode, PERFORMANCE);
    assert!(plan.writes.is_empty());
}

#[test]
fn guard_yields_to_profiles_and_other_plans_then_repairs_only_drift() {
    let mut plan = Plan::new();
    plan.apply(Preset::Light).unwrap();
    plan.writes.clear();
    plan.values.insert(PROCFREQMAX1.to_u128(), Ok(4500));
    plan.mode = PERFORMANCE;
    assert!(!guard::restore(&mut plan, Preset::Light, true).unwrap());
    plan.inactive = true;
    assert!(!guard::restore(&mut plan, Preset::Light, false).unwrap());
    assert!(plan.writes.is_empty());
    assert_eq!(plan.mode, PERFORMANCE);
    plan.inactive = false;
    assert!(guard::restore(&mut plan, Preset::Light, false).unwrap());
    assert_eq!(plan.writes, [PROCFREQMAX1]);
    assert_eq!(plan.mode, GUID::zeroed());
    assert!(!guard::restore(&mut plan, Preset::Light, false).unwrap());
    assert_eq!(plan.commits, 2);
}

#[test]
fn failed_guard_update_restores_the_previous_ac_preset() {
    let mut plan = Plan::new();
    plan.apply(Preset::Cpu).unwrap();
    let before = Snapshot::read(&plan).unwrap();
    assert!(before
        .apply(&mut plan, Preset::Gpu, || Err("save failed".into()))
        .is_err());
    assert_eq!(Snapshot::read(&plan).unwrap(), before);
    for preset in Preset::ALL {
        assert_eq!(guard::parse(preset.id()), Ok(Some(preset)));
    }
}

#[test]
#[ignore = "reads the local Windows 11 Balanced plan without writing it"]
fn read_local_ac_plan() {
    let power = Windows::open().unwrap();
    let snapshot = Snapshot::read(&power).unwrap();
    println!(
        "{} AC settings, mode {:?}",
        snapshot.values.len(),
        snapshot.mode
    );
}
