use super::*;

pub(super) struct SaverThreshold {
    draft: Option<Rc<str>>,
}

#[derive(Clone)]
pub(super) enum Msg {
    Edit(Option<Rc<str>>),
    Set(u32),
}

fn choices(current: Option<u32>) -> Vec<u32> {
    let mut values = vec![0, 10, 20, 30, 40, 50, 100];
    if let Some(percent) = current {
        if let Err(index) = values.binary_search(&percent) {
            values.insert(index, percent);
        }
    }
    values
}

fn custom_percent(text: &str) -> Option<u32> {
    let digits = text.trim();
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| (1..=99).contains(n))
}

impl Component for SaverThreshold {
    type Input = (Option<u32>, Callback<u32>);
    type Message = Msg;

    fn create(_: &Self::Input, _: &ComponentContext<Self>) -> Self {
        Self { draft: None }
    }

    fn update(&mut self, message: Msg, ctx: &ComponentContext<Self>) {
        match message {
            Msg::Edit(text) => self.draft = text,
            Msg::Set(value) => {
                self.draft = None;
                let (current, apply) = ctx.input();
                if *current != Some(value) {
                    apply.call(value);
                }
            }
        }
    }

    fn view(&self, &(current, _): &Self::Input, ctx: &mut ViewContext<Self>) -> View {
        let title = t("Turn on Windows Battery Saver automatically");
        if let Some(text) = &self.draft {
            let mut apply = Button::new().style(ButtonStyle::Accent).content(t("Apply"));
            if let Some(percent) = custom_percent(text) {
                apply = apply.on_click(ctx.message(Msg::Set(percent)));
            } else {
                apply = apply.is_enabled(false);
            }
            return control_row(
                &title,
                StackPanel::new()
                    .orientation(Orientation::Horizontal)
                    .spacing(8.0)
                    .children((
                        TextBox::new()
                            .width(84.0)
                            .placeholder_text("1-99")
                            .text(text)
                            .on_text_changed(ctx.callback(|text| Msg::Edit(Some(text)))),
                        TextBlock::new()
                            .text("%")
                            .vertical_alignment(VerticalAlignment::Center),
                        apply,
                        Button::new()
                            .content(t("Cancel"))
                            .on_click(ctx.message(Msg::Edit(None))),
                    ))
                    .into(),
            );
        }

        let values = choices(current);
        let selected = values.iter().position(|&v| Some(v) == current);
        let mut labels: Vec<_> = values
            .iter()
            .map(|&v| match v {
                0 => t("Never"),
                100 => t("Always"),
                _ => tf("At {0}%", &[&v.to_string()]),
            })
            .collect();
        labels.push(t("Custom§power"));
        combo_row(
            &title,
            labels,
            selected,
            ctx.callback(move |index: Option<usize>| match index {
                Some(i) if i == values.len() => {
                    let initial = current
                        .filter(|n| (1..=99).contains(n))
                        .map(|n| n.to_string())
                        .unwrap_or_default();
                    Msg::Edit(Some(initial.into()))
                }
                Some(i) if i < values.len() => Msg::Set(values[i]),
                _ => Msg::Edit(None),
            }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_system_threshold_has_exactly_one_sorted_entry() {
        assert_eq!(choices(None), [0, 10, 20, 30, 40, 50, 100]);
        for current in 0..=100 {
            let values = choices(Some(current));
            assert!(values.windows(2).all(|pair| pair[0] < pair[1]));
            assert!(values.contains(&current));
        }
    }

    #[test]
    fn custom_values_exclude_never_always_and_non_integers() {
        for text in ["0", "100", "", "15.5", "-1", "10%", "4294967296"] {
            assert_eq!(custom_percent(text), None);
        }
        for n in 1..=99 {
            assert_eq!(custom_percent(&n.to_string()), Some(n));
        }
    }
}
