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
        let before = Snapshot::read(self)?;
        before.apply(self, &before.preset(preset)?, || Ok(()))
    }
}

impl Power for Plan {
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
    fn mode(&self) -> Result<Option<Overlay>, String> {
        Ok(Some(Overlay {
            id: self.mode,
            per_source: true,
        }))
    }
    fn set_mode(&mut self, mode: GUID) -> Result<(), String> {
        if !self.reject_mode {
            self.mode = mode;
        }
        Ok(())
    }
}

#[test]
fn battery_pcie_fix_releases_only_the_battery_preset_even_while_plugged_in() {
    let change = Change::BatteryPcieSavings;
    for source in [Source::Ac, Source::Battery] {
        assert_eq!(change.destination(source), Source::Battery);
        assert_eq!(Change::Sync.destination(source), source.other());
        assert_eq!(Change::Select(Preset::Cpu).destination(source), source);
    }
    let mut battery = Plan::new();
    battery.apply(Preset::Light).unwrap();
    battery.writes.clear();
    let before = Snapshot::read(&battery).unwrap();
    let mut after = before.clone();
    let mut policy = Policy::Protect(Preset::Light);
    let next = after.edit(change).unwrap();
    before
        .apply(&mut battery, &after, || {
            policy = next;
            Ok(())
        })
        .unwrap();
    assert_eq!(policy, Policy::Custom);
    assert_eq!(battery.writes, [ASPM]);
    assert_eq!(after.value(ASPM), Some(2));
    assert_eq!(after.value(PROCFREQMAX), Some(2800));
    assert!(!after.current(Source::Battery, policy).protected);
}

#[test]
fn paused_guard_does_not_claim_the_current_plan_or_hide_manual_controls() {
    let mut snapshot = Snapshot::read(&Plan::new()).unwrap();
    for mode in [
        None,
        Some(Overlay {
            id: GUID::zeroed(),
            per_source: false,
        }),
    ] {
        snapshot.mode = mode;
        let state = snapshot.current(Source::Ac, Policy::Protect(Preset::Light));
        assert!(!state.supports_presets);
        assert_eq!(state.selected, None);
        assert!(state.protected);
        assert!(state.turbo.is_some());
        assert!(snapshot.preset(Preset::Light).is_err());
    }
    snapshot.edit(Change::Windows("Performance")).unwrap();
    assert_eq!(
        snapshot.mode,
        Some(Overlay {
            id: PERFORMANCE,
            per_source: false
        })
    );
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
    assert_eq!(
        Snapshot::read(&plan)
            .unwrap()
            .current(Source::Ac, Policy::Detect)
            .selected,
        None
    );
    for key in [PROCFREQMAX1, PROCFREQMAX2, MIN_CORES1, INTEL_GRAPHICS_PLAN] {
        plan.values.remove(&key.to_u128());
    }
    plan.apply(Preset::Light).unwrap();
    assert_eq!(
        Snapshot::read(&plan)
            .unwrap()
            .current(Source::Ac, Policy::Detect)
            .selected,
        Some(Preset::Light)
    );
    assert_eq!(plan.writes.len(), 6);
    plan.writes.clear();
    plan.values.insert(PROCFREQMAX2.to_u128(), Err(5));
    assert!(plan.apply(Preset::Cpu).is_err());
    plan.values.remove(&PROCFREQMAX2.to_u128());
    plan.values.remove(&SWITCHABLE_GRAPHICS_SETTING.to_u128());
    assert!(!Snapshot::read(&plan).unwrap().supports_presets());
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
fn custom_stays_selected_even_at_exact_preset_values() {
    let mut plan = Plan::new();
    plan.apply(Preset::Light).unwrap();
    let live = Snapshot::read(&plan).unwrap();
    for source in [Source::Ac, Source::Battery] {
        let custom = live.current(source, Policy::Custom);
        assert_eq!(custom.selected, None);
        assert!(!custom.protected);
        assert_eq!(custom.turbo, Some("gaming"));
        assert_eq!(
            live.current(source, Policy::Detect).selected,
            Some(Preset::Light)
        );
        let mut target = live.clone();
        let policy = target.edit(Change::Select(Preset::Cpu)).unwrap();
        let selected = target.current(source, policy);
        assert_eq!(selected.selected, Some(Preset::Cpu));
        assert!(selected.protected);
        assert_ne!(source.key(), source.other().key());
    }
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
        .apply(&mut plan, &before.preset(Preset::Gpu).unwrap(), || Err(
            "save failed".into()
        ))
        .is_err());
    assert_eq!(Snapshot::read(&plan).unwrap(), before);
    for preset in Preset::ALL {
        assert_eq!(Policy::parse(preset.id()), Ok(Policy::Protect(preset)));
    }
}

#[test]
fn both_windows_mode_readers_normalize_balanced() {
    for per_source in [false, true] {
        assert_eq!(
            Overlay::new(BALANCED, per_source),
            Overlay::new(GUID::zeroed(), per_source)
        );
        assert_eq!(Overlay::new(PERFORMANCE, per_source).id, PERFORMANCE);
    }
}

#[test]
#[ignore = "reads the local Windows 11 Balanced plan without writing it"]
fn read_local_source_plans() {
    for source in [Source::Ac, Source::Battery] {
        let snapshot = Snapshot::read(&Windows::open(BALANCED, source)).unwrap();
        assert_eq!(
            Windows::legacy_mode(source).map(|m| m.id),
            snapshot.mode.map(|m| m.id)
        );
        println!(
            "{:?}",
            snapshot.current(source, Policy::load(source).unwrap())
        );
        assert!(snapshot.supports_presets());
    }
}

#[test]
fn sync_copies_raw_values_and_rolls_back_destination_on_a_source_change() {
    let mut ac = Plan::new();
    ac.apply(Preset::Light).unwrap();
    ac.values.insert(PROCFREQMAX1.to_u128(), Ok(2500));
    let mut dc = Plan::new();
    dc.apply(Preset::Saver).unwrap();
    let source = Snapshot::read(&ac).unwrap();
    let before = Snapshot::read(&dc).unwrap();
    let mut custom = source.clone();
    assert_eq!(
        custom.edit(Change::Graphics("balanced")),
        Ok(Policy::Custom)
    );
    assert_eq!(
        custom.edit(Change::Windows("Efficiency")),
        Ok(Policy::Custom)
    );
    assert!(before
        .apply(&mut dc, &custom, || Err("unplugged".into()))
        .is_err());
    assert_eq!(Snapshot::read(&dc).unwrap(), before);
    before.apply(&mut dc, &custom, || Ok(())).unwrap();
    assert_eq!(Snapshot::read(&dc).unwrap(), custom);
    assert_eq!(custom.value(PROCFREQMAX1), Some(2500));
    assert_eq!(custom.value(PROCFREQMAX), Some(2800));
    assert_eq!(Snapshot::read(&ac).unwrap(), source);
    custom.edit(Change::Turbo("off")).unwrap();
    for key in [PERFBOOSTMODE, PROCFREQMAX, PROCFREQMAX1, PROCFREQMAX2] {
        assert_eq!(custom.value(key), Some(0));
    }
}
