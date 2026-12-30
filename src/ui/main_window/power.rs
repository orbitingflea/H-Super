use super::*;
use crate::features::power_tuning::presets::{Change, Current, Preset, Source};
use crate::ui::power_choices::{TURBO, WINDOWS};

fn option(label: &str, selected: bool, on_click: Callback<()>) -> Button {
    Button::new()
        .style(if selected {
            ButtonStyle::Accent
        } else {
            ButtonStyle::Default
        })
        .horizontal_alignment(HorizontalAlignment::Stretch)
        .min_height(36.0)
        .padding(Thickness::new(5.0, 6.0, 5.0, 6.0))
        .content(
            TextBlock::new()
                .text(t(label))
                .text_wrapping(TextWrapping::Wrap),
        )
        .on_click(on_click)
}

fn power_controls(current: Current, ctx: &mut ViewContext<MainWindow>, c: UiColors) -> Vec<View> {
    let source = current.source;
    let mut out = Vec::new();
    let click = |change| ctx.message(MainMsg::PowerChange(source, change));
    if current.supports_presets {
        let buttons: Vec<View> = Preset::ALL
            .into_iter()
            .map(Some)
            .chain([None])
            .enumerate()
            .map(|(index, p)| {
                option(
                    Preset::label(p),
                    current.selected == p,
                    click(p.map_or(Change::Custom, Change::Select)),
                )
                .grid_column(index as i32)
                .into()
            })
            .collect();
        out.push(
            Grid::new()
                .columns([GridLength::Star(1.0); 5])
                .column_spacing(6.0)
                .children(buttons)
                .into(),
        );
    }
    let scope = t(match source {
        Source::Ac => "Editing plugged-in settings",
        Source::Battery => "Editing battery settings",
    });
    let sync = button_row(
        &scope,
        None,
        &t("Apply to both"),
        current.supports_presets,
        c,
        click(Change::Sync),
    );
    let mut rows = vec![sync];
    if current.selected.is_some() || current.protected {
        rows.push(toggle_row(
            None,
            &t("Protect preset"),
            (!current.supports_presets)
                .then(|| {
                    t("Protection paused. The Balanced plan and supported hardware are required.")
                })
                .as_deref(),
            current.protected,
            true,
            c,
            ctx.callback(move |on| {
                MainMsg::PowerChange(
                    source,
                    current
                        .selected
                        .filter(|_| on)
                        .map_or(Change::Unprotect, Change::Select),
                )
            }),
        ));
    }
    out.push(grouped_card_with_dividers(rows, c));
    if current.selected.is_none() {
        let mut columns = Vec::<View>::new();
        let mut column = |name: &str,
                          active: Option<&str>,
                          options: &[(&'static str, &str)],
                          change: fn(&'static str) -> Change<'static>| {
            if let Some(active) = active {
                let mut rows = vec![section_title(&t(name))];
                for &(value, label) in options {
                    rows.push(option(label, value == active, click(change(value))).into());
                }
                columns.push(
                    StackPanel::new()
                        .grid_column(columns.len() as i32)
                        .spacing(6.0)
                        .children(rows)
                        .into(),
                );
            }
        };
        column(
            "Windows power mode",
            current.windows,
            &WINDOWS,
            Change::Windows,
        );
        column("CPU Turbo Boost", current.turbo, &TURBO, Change::Turbo);
        column(
            "Integrated graphics",
            current.graphics,
            &[
                ("performance", "Max performance"),
                ("balanced", "Balanced"),
                ("battery", "Max battery"),
            ],
            Change::Graphics,
        );
        if !columns.is_empty() {
            out.push(
                Grid::new()
                    .columns(vec![GridLength::Star(1.0); columns.len()])
                    .column_spacing(12.0)
                    .children(columns)
                    .into(),
            );
        }
    }
    out
}

impl MainWindow {
    pub(super) fn render_power_mode(&self, ctx: &mut ViewContext<Self>, c: UiColors) -> Vec<View> {
        let p = &self.snap.performance;
        let mut out = match self.snap.power_tuning.current {
            Some(current) => power_controls(current, ctx, c),
            None => vec![info_row(
                None,
                &t("Power setting unavailable."),
                None,
                None,
                c,
            )],
        };
        if p.honor_supported {
            out.push(section_title(&t("Performance mode (Fn+P)")));
            let mut perf_rows = vec![
                choice_row(
                    &t("Balanced§honor"),
                    Some(&t("Default balanced laptop power mode.")),
                    p.honor_mode == "Smart",
                    c,
                    ctx.message(MainMsg::PerfMode("Smart")),
                ),
                choice_row(
                    &t("Performance§honor"),
                    Some(&t(
                        "Unlocks higher power limits on AC power (requires 20% battery).",
                    )),
                    p.honor_mode == "Performance",
                    c,
                    ctx.message(MainMsg::PerfMode("Performance")),
                ),
            ];
            if p.hunter_supported {
                perf_rows.push(choice_row(
                    &t("Hunter"),
                    Some(&t(
                        "Maximum performance mode on models with 3 modes (Fn+P).",
                    )),
                    p.honor_mode == "Hunter",
                    c,
                    ctx.message(MainMsg::PerfMode("Hunter")),
                ));
            }
            out.push(grouped_card_with_dividers(perf_rows, c));

            let mode_block_reason = if !self.snap.power.plugged_in {
                Some(if p.hunter_supported {
                    t("Connect the charger to use Performance / Hunter mode.")
                } else {
                    t("Connect the charger to use Performance mode.")
                })
            } else if self.snap.power.percent.is_some_and(|pct| pct < 20) {
                Some(if p.hunter_supported {
                    t("Charge the battery above 20% to use Performance / Hunter mode.")
                } else {
                    t("Charge the battery above 20% to use Performance mode.")
                })
            } else if p.hunter_supported && self.snap.sensors.charger_watts.is_some_and(|w| w < 90)
            {
                Some(t(
                    "Connect the original high-wattage charger to use Hunter mode.",
                ))
            } else {
                None
            };
            if let Some(reason) = mode_block_reason {
                let hdr = if p.hunter_supported {
                    t("Why Hunter mode may be unavailable")
                } else {
                    t("Why Performance mode may be unavailable")
                };
                out.push(grouped_card(vec![info_row(
                    Some("\u{E7BA}"),
                    &hdr,
                    Some(&reason),
                    None,
                    c,
                )]));
            }
        }

        let ap = &self.snap.app_profiles;
        let mut ap_rows = vec![toggle_row(
            Some("\u{E7FC}"),
            &t("App auto-profiles (.exe)"),
            Some(&t("Automatically switches power mode, Turbo Boost and refresh rate when a chosen game or app is focused.")),
            ap.enabled,
            true,
            c,
            ctx.callback(MainMsg::ToggleAppProfiles),
        )];
        if let Some(ref active) = ap.active_exe {
            ap_rows.push(info_row(
                Some("\u{E768}"),
                &t("Active profile"),
                None,
                Some(active),
                c,
            ));
        }
        for rule in &ap.rules {
            let mut desc_parts = Vec::new();
            if let Some(ref pm) = rule.performance_mode {
                desc_parts.push(pm.clone());
            }
            if let Some(ref tb) = rule.turbo_mode {
                if let Some((_, label)) = TURBO.iter().find(|(id, _)| *id == tb) {
                    desc_parts.push(format!("{}: {}", t("CPU Turbo Boost"), t(label)));
                }
            }
            if let Some(hz) = rule.refresh_hz {
                desc_parts.push(format!("{hz} Hz"));
            }
            let desc = desc_parts.join(" · ");
            ap_rows.push(action_row(
                Some("\u{E74D}"),
                &rule.exe_name,
                if desc.is_empty() {
                    None
                } else {
                    Some(desc.as_str())
                },
                Some(&t("Remove")),
                c,
                ctx.message(MainMsg::RemoveAppProfile(rule.exe_name.clone())),
            ));
        }
        ap_rows.push(action_row(
            Some("\u{E710}"),
            &t("Add game or app (.exe)"),
            Some(&t("Temporarily limits CPU boost to 3.6 GHz and requests high performance and maximum refresh rate.")),
            None,
            c,
            ctx.message(MainMsg::AddAppProfile),
        ));
        out.push(section_title(&t("App auto-profiles")));
        out.push(grouped_card_with_dividers(ap_rows, c));

        out
    }
}
