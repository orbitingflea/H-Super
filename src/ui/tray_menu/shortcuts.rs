use super::{is_item_visible, push_placed, TrayEntry};
use crate::features::audio::{self, MicScene};
use crate::features::charge_limit;
use crate::features::power_tuning::presets::{self, Preset};
use crate::i18n::t;
use crate::native::registry::{self, H_SUPER_KEY};
use crate::native::win32;

const SCENES: [(MicScene, &str); 3] = [
    (MicScene::Single, "Single person"),
    (MicScene::Group, "Group"),
    (MicScene::Ambient, "Surroundings"),
];
const LIMITS: [(&str, &str, &str); 4] = [
    ("chg_home", "Home", "Home · 40–70%"),
    ("chg_office", "Office", "Office · 70–90%"),
    ("chg_travel", "Travel", "Travel · 95–100%"),
    ("chg_off", "Off", "Off · always 100%"),
];

fn item(key: String, label: &str, checked: bool) -> TrayEntry {
    TrayEntry::Item {
        key,
        label: t(label),
        checked,
    }
}

fn power(selected: Option<Preset>) -> TrayEntry {
    TrayEntry::Submenu {
        key: "sub_ac_presets",
        label: t("Power presets (AC only)"),
        items: Preset::ALL
            .into_iter()
            .map(|p| item(format!("ac_{}", p.id()), p.label(), selected == Some(p)))
            .collect(),
    }
}

fn microphone(scene: &str) -> TrayEntry {
    TrayEntry::Submenu {
        key: "sub_mic_scene",
        label: t("Mic noise reduction"),
        items: SCENES
            .into_iter()
            .map(|(mode, label)| {
                item(
                    format!("mic_{}", mode.as_str()),
                    label,
                    scene == mode.as_str(),
                )
            })
            .collect(),
    }
}

fn charge(current: Option<&str>, once: bool) -> TrayEntry {
    let mut items: Vec<_> = LIMITS
        .into_iter()
        .map(|(key, mode, label)| item(key.into(), label, !once && current == Some(mode)))
        .collect();
    items.push(TrayEntry::Separator("sep_chg"));
    items.push(item("chg_once".into(), "Charge to 100% once", once));
    TrayEntry::Submenu {
        key: "sub_chg",
        label: t("Charge limit"),
        items,
    }
}

pub(super) fn append(main: &mut Vec<TrayEntry>, more: &mut Vec<TrayEntry>) {
    if is_item_visible("ac_presets") {
        if let Some(available) = presets::available() {
            push_placed("ac_presets", power(available.selected), main, more);
        }
    }
    if is_item_visible("mic_scene") {
        if let Some(scene) = audio::scenes::current() {
            push_placed("mic_scene", microphone(scene.as_str()), main, more);
        }
    }
    if is_item_visible("charge") {
        let current = registry::read_hkcu_string(H_SUPER_KEY, "Charge.Current")
            .or_else(|| registry::read_hkcu_string(H_SUPER_KEY, "Charge.Chosen"));
        let once = registry::read_hkcu_flag(H_SUPER_KEY, "Charge.Once").unwrap_or(false);
        push_placed("charge", charge(current.as_deref(), once), main, more);
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Power(Preset),
    Mic(MicScene),
    Charge(&'static str),
    ChargeOnce,
}

impl Action {
    pub fn from_key(key: &str) -> Option<Self> {
        if let Some(id) = key.strip_prefix("ac_") {
            return Preset::ALL
                .into_iter()
                .find(|p| p.id() == id)
                .map(Self::Power);
        }
        if let Some(scene) = key.strip_prefix("mic_") {
            return MicScene::parse(scene).ok().map(Self::Mic);
        }
        if key == "chg_once" {
            return Some(Self::ChargeOnce);
        }
        LIMITS
            .into_iter()
            .find(|entry| entry.0 == key)
            .map(|(_, mode, _)| Self::Charge(mode))
    }

    pub fn submit(self) {
        match self {
            Self::Power(preset) => submit_setting(move || presets::apply(preset)),
            Self::Mic(scene) => {
                audio::scenes::select(scene, |result| {
                    if let Err(error) = result {
                        use crate::ui::osd_window::{post_popup, PopupIcon};
                        post_popup(
                            PopupIcon::Warning,
                            t("Mic noise reduction"),
                            Some(t(&error)),
                            None,
                        );
                    }
                });
            }
            Self::Charge(mode) => submit_setting(move || charge_limit::choose_preset(mode)),
            Self::ChargeOnce => submit_setting(|| {
                let once =
                    registry::try_read_hkcu_dword(H_SUPER_KEY, "Charge.Once")?.unwrap_or(0) != 0;
                charge_limit::set_charge_once(!once, win32::get_power_state().plugged_in)
            }),
        }
    }
}

fn submit_setting(apply: impl FnOnce() -> Result<(), String> + Send + 'static) {
    crate::reactor::controls::submit(move || {
        if let Err(error) = apply() {
            std::thread::spawn(move || {
                use windows::core::{w, PCWSTR};
                use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONWARNING};
                let message = win32::to_wide(&t(&error));
                unsafe {
                    let _ = MessageBoxW(
                        None,
                        PCWSTR(message.as_ptr()),
                        w!("H-Super"),
                        MB_ICONWARNING,
                    );
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions(entry: TrayEntry) -> Vec<(Action, bool)> {
        let TrayEntry::Submenu { items, .. } = entry else {
            panic!()
        };
        items
            .into_iter()
            .filter_map(|row| match row {
                TrayEntry::Item { key, checked, .. } => {
                    Some((Action::from_key(&key).unwrap(), checked))
                }
                TrayEntry::Separator(_) => None,
                _ => panic!(),
            })
            .collect()
    }

    #[test]
    fn routes_preset_and_mic_choices_without_using_translated_labels() {
        assert_eq!(
            actions(power(Some(Preset::Light))),
            [
                (Action::Power(Preset::Saver), false),
                (Action::Power(Preset::Light), true),
                (Action::Power(Preset::Cpu), false),
                (Action::Power(Preset::Gpu), false),
            ]
        );
        assert!(actions(power(None)).iter().all(|(_, checked)| !checked));
        assert_eq!(
            actions(microphone("Group")),
            [
                (Action::Mic(MicScene::Single), false),
                (Action::Mic(MicScene::Group), true),
                (Action::Mic(MicScene::Ambient), false),
            ]
        );
        for key in [
            "ac_unknown",
            "mic_unknown",
            "chg_test",
            "turbo_full",
            "snd_spatial",
        ] {
            assert_eq!(Action::from_key(key), None);
        }
    }

    #[test]
    #[ignore = "reads local AC and Realtek settings without applying a shortcut"]
    fn read_local_shortcuts() {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while audio::scenes::current().is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let (mut main, mut more) = (Vec::new(), Vec::new());
        append(&mut main, &mut more);
        for menu in main.into_iter().chain(more) {
            if let TrayEntry::Submenu {
                ref label,
                ref items,
                ..
            } = menu
            {
                println!(
                    "{label}: {} choices",
                    items
                        .iter()
                        .filter(|i| matches!(i, TrayEntry::Item { .. }))
                        .count()
                );
            }
            assert!(actions(menu).iter().filter(|(_, checked)| *checked).count() <= 1);
        }
    }

    #[test]
    fn temporary_full_charge_is_distinct_from_permanently_disabling_protection() {
        assert_eq!(
            actions(charge(Some("Off"), true)),
            [
                (Action::Charge("Home"), false),
                (Action::Charge("Office"), false),
                (Action::Charge("Travel"), false),
                (Action::Charge("Off"), false),
                (Action::ChargeOnce, true),
            ]
        );
        for (_, mode, _) in LIMITS {
            assert!(actions(charge(Some(mode), false)).contains(&(Action::Charge(mode), true)));
        }
    }
}
