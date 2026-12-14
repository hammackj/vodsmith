//! Controls of the Censor effect: style, strength / size / colour,
//! the range, and the button that puts its box on the preview. The box
//! itself is edited on the preview (`ui/censor.rs`) and the range also on
//! the track's lane (`timeline/censor_lane.rs`).

use egui::{DragValue, Id, Ui};
use vodsmith_core::censor::{BLUR_MAX, BLUR_MIN, CensorParams, CensorStyle, PIXEL_MAX, PIXEL_MIN};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Effect, EffectParams};
use vodsmith_core::time::Ns;

use super::EffectUi;
use crate::ui::censor as editor;

pub struct CensorUi;

/// The style a new choice in the combo starts from.
pub fn default_style(name: &str) -> CensorStyle {
    match name {
        "pixelate" => CensorStyle::Pixelate { size: 16 },
        "solid" => CensorStyle::Solid { colour: [0, 0, 0] },
        _ => CensorStyle::Blur { strength: 30 },
    }
}

fn edit(effect: &Effect, c: CensorParams) -> Option<EditCommand> {
    (effect.params != EffectParams::Censor(c)).then_some(EditCommand::EditEffect {
        id: effect.id,
        enabled: None,
        params: Some(EffectParams::Censor(c)),
    })
}

/// A drag value whose edit ends as one result: the value being dragged lives
/// in egui's temp memory until the drag (or typing) is over, as in `gain`.
fn drag(
    ui: &mut Ui,
    key: (&'static str, u64),
    cur: f64,
    range: std::ops::RangeInclusive<f64>,
    speed: f64,
    suffix: &str,
) -> Option<f64> {
    let id = Id::NULL.with(key);
    let mut v = ui.data(|d| d.get_temp::<f64>(id)).unwrap_or(cur);
    let resp = ui.add(
        DragValue::new(&mut v)
            .range(range)
            .speed(speed)
            .suffix(suffix),
    );
    if resp.changed() {
        ui.data_mut(|d| d.insert_temp(id, v));
    }
    if resp.drag_stopped() || resp.lost_focus() {
        ui.data_mut(|d| d.remove::<f64>(id));
        return ((v - cur).abs() > 1e-9).then_some(v);
    }
    None
}

impl EffectUi for CensorUi {
    fn controls(&self, ui: &mut Ui, effect: &Effect) -> Option<EditCommand> {
        let EffectParams::Censor(c) = effect.params else {
            return None;
        };
        let mut out = None;
        let n = effect.id.0;
        ui.horizontal(|ui| {
            ui.label("Style");
            egui::ComboBox::from_id_salt(("censor_style", n))
                .selected_text(c.style.name())
                .show_ui(ui, |ui| {
                    for name in ["blur", "pixelate", "solid"] {
                        if ui.selectable_label(c.style.name() == name, name).clicked()
                            && c.style.name() != name
                        {
                            out = edit(
                                effect,
                                CensorParams {
                                    style: default_style(name),
                                    ..c
                                },
                            );
                        }
                    }
                });
            match c.style {
                CensorStyle::Blur { strength } => {
                    ui.label("Strength");
                    if let Some(v) = drag(
                        ui,
                        ("censor_strength", n),
                        f64::from(strength),
                        f64::from(BLUR_MIN)..=f64::from(BLUR_MAX),
                        0.5,
                        "",
                    ) {
                        out = edit(
                            effect,
                            CensorParams {
                                style: CensorStyle::Blur {
                                    strength: v.round() as u32,
                                },
                                ..c
                            },
                        );
                    }
                }
                CensorStyle::Pixelate { size } => {
                    ui.label("Block size");
                    if let Some(v) = drag(
                        ui,
                        ("censor_size", n),
                        f64::from(size),
                        f64::from(PIXEL_MIN)..=f64::from(PIXEL_MAX),
                        0.5,
                        " px",
                    ) {
                        out = edit(
                            effect,
                            CensorParams {
                                style: CensorStyle::Pixelate {
                                    size: v.round() as u32,
                                },
                                ..c
                            },
                        );
                    }
                }
                CensorStyle::Solid { colour } => {
                    for (i, name) in ["R", "G", "B"].into_iter().enumerate() {
                        ui.label(name);
                        if let Some(v) = drag(
                            ui,
                            ("censor_colour", n * 4 + i as u64),
                            f64::from(colour[i]),
                            0.0..=255.0,
                            1.0,
                            "",
                        ) {
                            let mut next = colour;
                            next[i] = v.round() as u8;
                            out = edit(
                                effect,
                                CensorParams {
                                    style: CensorStyle::Solid { colour: next },
                                    ..c
                                },
                            );
                        }
                    }
                    let [r, g, b] = colour;
                    let (swatch, _) =
                        ui.allocate_exact_size(egui::vec2(18.0, 18.0), egui::Sense::hover());
                    ui.painter()
                        .rect_filled(swatch, 2, egui::Color32::from_rgb(r, g, b));
                }
            }
        });
        ui.horizontal(|ui| {
            ui.label("From");
            if let Some(v) = drag(
                ui,
                ("censor_start", n),
                c.start.as_secs_f64(),
                0.0..=c.end.as_secs_f64() - 0.04,
                0.05,
                " s",
            ) {
                out = edit(
                    effect,
                    CensorParams {
                        start: Ns::from_secs_f64(v),
                        ..c
                    },
                );
            }
            ui.label("to");
            if let Some(v) = drag(
                ui,
                ("censor_end", n),
                c.end.as_secs_f64(),
                c.start.as_secs_f64() + 0.04..=36_000.0,
                0.05,
                " s",
            ) {
                out = edit(
                    effect,
                    CensorParams {
                        end: Ns::from_secs_f64(v),
                        ..c
                    },
                );
            }
        });
        ui.horizontal(|ui| {
            let editing = editor::selected(ui.ctx()) == Some(effect.id);
            let label = if editing {
                "Editing on preview"
            } else {
                "Edit box on preview"
            };
            if ui
                .add_enabled(!editing, egui::Button::new(label))
                .on_hover_text("Drag the box on the preview; every drag sets a key at the playhead")
                .clicked()
            {
                editor::select(ui.ctx(), Some(effect.id));
            }
        });
        out
    }

    fn summary(&self, effect: &Effect) -> String {
        let EffectParams::Censor(c) = effect.params else {
            return String::new();
        };
        let style = match c.style {
            CensorStyle::Blur { strength } => format!("blur {strength}"),
            CensorStyle::Pixelate { size } => format!("pixelate {size} px"),
            CensorStyle::Solid { .. } => "solid".to_string(),
        };
        let keys = editor::key_times(effect).len();
        let range = format!("{} - {}", c.start.to_clock(), c.end.to_clock());
        if keys > 0 {
            format!("{style}, {range}, {keys} keys")
        } else {
            format!("{style}, {range}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::model::{EffectId, EffectOwner, TrackId};

    fn effect(c: CensorParams) -> Effect {
        Effect {
            id: EffectId(3),
            owner: EffectOwner::Track(TrackId(1)),
            enabled: true,
            params: EffectParams::Censor(c),
            keys: Vec::new(),
        }
    }

    #[test]
    fn the_summary_names_the_style_and_range() {
        let s = CensorUi.summary(&effect(CensorParams::DEFAULT));
        assert!(s.starts_with("blur 30, "), "{s}");
    }

    #[test]
    fn an_edit_that_changes_nothing_is_no_command() {
        let c = CensorParams::DEFAULT;
        let e = effect(c);
        assert!(edit(&e, c).is_none());
        assert!(matches!(
            edit(
                &e,
                CensorParams {
                    style: default_style("solid"),
                    ..c
                }
            ),
            Some(EditCommand::EditEffect {
                params: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn the_section_offers_censors_on_tracks_and_edit_box_selects_one() {
        use crate::ui::{effects, theme};
        use egui_kittest::Harness;
        use egui_kittest::kittest::Queryable;
        use vodsmith_core::edit::EditCommand;
        use vodsmith_core::testutil::*;
        let mut p = project_with_assets();
        insert(&mut p, vec![clip(10, V1, secs(0), secs(20))]);
        run(
            &mut p,
            EditCommand::AddEffect {
                owner: EffectOwner::Track(V1),
                params: EffectParams::Censor(CensorParams::DEFAULT),
                index: None,
            },
        );
        let id = p.effects[0].id;
        let clip_owner = EffectOwner::Clip(vodsmith_core::model::ClipId(10));
        let mut h = Harness::builder()
            .with_accessibility_check(false)
            .with_context_setup(theme::apply)
            .build_ui(move |ui| {
                let mut commands = Vec::new();
                effects::section(ui, &p, EffectOwner::Track(V1), &mut commands);
                ui.separator();
                effects::section(ui, &p, clip_owner, &mut commands);
            });
        h.run();
        // The track's row has the controls and the censor in the add row;
        // the clip's add row has no Censor button.
        assert_eq!(h.query_all_by_label("Censor box").count(), 2, "row + add");
        assert_eq!(editor::selected(&h.ctx), None);
        h.get_by_label("Edit box on preview").click();
        h.run();
        assert_eq!(editor::selected(&h.ctx), Some(id));
    }
}
