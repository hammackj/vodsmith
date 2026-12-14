//! Title editor: a popover with the text, position preset and size
//! of one title clip. Opened by a double-click on a title, the clip menu's
//! "Edit title..." or right after adding a title with T.
//!
//! Text commits when the field loses focus (or the popover closes), preset and
//! size commit at once, each as one `EditTitle` so one change is one undo
//! step.

use egui::{Align2, DragValue, Frame, Id, Margin, Order, Pos2, Stroke, TextEdit, Ui};
use vodsmith_core::edit::EditCommand;
use vodsmith_core::model::{Clip, ClipContent, ClipId, Project, TitlePreset, TitleStyle};

use super::{theme, widgets};

const WIDTH: f32 = 280.0;

const PRESETS: [(TitlePreset, &str); 4] = [
    (TitlePreset::LowerThird, "Lower third"),
    (TitlePreset::Center, "Center"),
    (TitlePreset::Top, "Top"),
    (TitlePreset::Caption, "Caption"),
];

/// The command for a text edit, `None` when nothing changed.
fn text_command(clip: &Clip, text: &str) -> Option<EditCommand> {
    let ClipContent::Title { text: old, .. } = &clip.content else {
        return None;
    };
    (!text.trim().is_empty() && text != old).then(|| EditCommand::EditTitle {
        clip: clip.id,
        text: Some(text.to_owned()),
        style: None,
    })
}

/// The command for a style edit, `None` when nothing changed.
fn style_command(clip: &Clip, style: TitleStyle) -> Option<EditCommand> {
    let ClipContent::Title { style: old, .. } = &clip.content else {
        return None;
    };
    (style != *old).then_some(EditCommand::EditTitle {
        clip: clip.id,
        text: None,
        style: Some(style),
    })
}

struct Open {
    clip: ClipId,
    anchor: Pos2,
    /// The text while the field is being edited.
    text: Option<String>,
    /// Focus the field on the first frame.
    fresh: bool,
    /// Frame the popover opened on (the opening click must not close it).
    opened_on: u64,
}

#[derive(Default)]
pub struct TitleEditor {
    open: Option<Open>,
}

impl TitleEditor {
    /// Opens the popover for `clip` at `anchor`. False (and stays closed)
    /// when `clip` is not a title.
    pub fn open(
        &mut self,
        ctx: &egui::Context,
        project: &Project,
        clip: ClipId,
        anchor: Pos2,
    ) -> bool {
        if !project
            .clip(clip)
            .is_some_and(|c| matches!(c.content, ClipContent::Title { .. }))
        {
            return false;
        }
        self.open = Some(Open {
            clip,
            anchor,
            text: None,
            fresh: true,
            opened_on: ctx.cumulative_pass_nr(),
        });
        true
    }

    /// Shows the popover; returns the commands to run through the edit path.
    pub fn show(&mut self, ctx: &egui::Context, project: &Project) -> Vec<EditCommand> {
        let mut commands = Vec::new();
        let Some(st) = self.open.as_mut() else {
            return commands;
        };
        let Some(clip) = project
            .clip(st.clip)
            .filter(|c| matches!(c.content, ClipContent::Title { .. }))
        else {
            // Deleted (or undone away) while open.
            self.open = None;
            return commands;
        };
        let mut done = false;
        let area = egui::Area::new(Id::NULL.with("title_edit"))
            .order(Order::Foreground)
            .fixed_pos(st.anchor)
            .pivot(Align2::LEFT_TOP)
            .show(ctx, |ui| {
                Frame::popup(ui.style())
                    .fill(theme::SURFACE_2)
                    .stroke(Stroke::new(1.0, theme::BORDER))
                    .corner_radius(theme::R_BUTTON)
                    .inner_margin(Margin::same(theme::SP_12 as i8))
                    .show(ui, |ui| {
                        ui.set_width(WIDTH);
                        done = body(ui, st, clip, &mut commands);
                    });
            });
        // A click in the preset list (a popup of its own) is not "outside".
        let outside_click = !egui::Popup::is_any_open(ctx)
            && ctx.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer
                        .interact_pos()
                        .is_some_and(|p| !area.response.rect.contains(p))
            })
            && ctx.cumulative_pass_nr() != st.opened_on;
        let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        if done || outside_click || escape {
            // A text still being typed commits when the popover closes,
            // except on Escape, which discards it.
            if !escape && let Some(text) = st.text.take() {
                commands.extend(text_command(clip, &text));
            }
            self.open = None;
        }
        commands
    }
}

/// The popover contents. Returns true when "Done" was pressed.
fn body(ui: &mut Ui, st: &mut Open, clip: &Clip, commands: &mut Vec<EditCommand>) -> bool {
    let ClipContent::Title { text, style } = &clip.content else {
        return false;
    };
    widgets::section_header(ui, "Title");
    let mut edited = st.text.clone().unwrap_or_else(|| text.clone());
    let resp = ui.add(
        TextEdit::multiline(&mut edited)
            .desired_rows(2)
            .desired_width(f32::INFINITY),
    );
    if st.fresh {
        st.fresh = false;
        resp.request_focus();
        // Select everything so typing replaces the placeholder.
        if let Some(mut state) = TextEdit::load_state(ui.ctx(), resp.id) {
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::two(
                    egui::text::CCursor::new(0),
                    egui::text::CCursor::new(edited.chars().count()),
                )));
            state.store(ui.ctx(), resp.id);
        }
    }
    if resp.changed() {
        st.text = Some(edited);
    }
    if resp.lost_focus()
        && let Some(t) = st.text.take()
    {
        commands.extend(text_command(clip, &t));
    }
    ui.add_space(theme::SP_8);

    egui::Grid::new("title_edit_grid")
        .num_columns(2)
        .spacing([theme::SP_12, theme::SP_8])
        .show(ui, |ui| {
            ui.label("Position");
            let mut preset = style.preset;
            let shown = PRESETS
                .iter()
                .find(|(p, _)| *p == preset)
                .map_or("", |(_, n)| *n);
            egui::ComboBox::from_id_salt("title_preset")
                .selected_text(shown)
                .show_ui(ui, |ui| {
                    for (p, name) in PRESETS {
                        ui.selectable_value(&mut preset, p, name);
                    }
                });
            if preset != style.preset {
                commands.extend(style_command(clip, TitleStyle { preset, ..*style }));
            }
            ui.end_row();

            ui.label("Size");
            let mut size = style.size;
            let resp = ui.add(
                DragValue::new(&mut size)
                    .range(8..=400)
                    .speed(1.0)
                    .suffix(" px"),
            );
            if (resp.drag_stopped() || resp.lost_focus()) && size != style.size {
                commands.extend(style_command(clip, TitleStyle { size, ..*style }));
            }
            resp.on_hover_text("Font size in pixels at 1080p; scales with the output size");
            ui.end_row();
        });
    ui.add_space(theme::SP_8);
    widgets::button(ui, "Done").clicked()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vodsmith_core::testutil::{O1, project_with_assets, run, secs};
    use vodsmith_core::time::Range;

    fn title() -> Clip {
        let mut p = project_with_assets();
        run(
            &mut p,
            EditCommand::AddTitle {
                track: O1,
                range: Range::new(secs(0), secs(3)),
                text: "Boss".into(),
                style: TitleStyle::default(),
            },
        );
        p.clips.into_iter().find(Clip::is_title).unwrap()
    }

    #[test]
    fn text_command_only_when_changed_and_not_blank() {
        let c = title();
        assert!(text_command(&c, "Boss").is_none());
        assert!(text_command(&c, "  ").is_none());
        let Some(EditCommand::EditTitle { text, style, .. }) = text_command(&c, "Dragon") else {
            panic!("expected EditTitle");
        };
        assert_eq!((text.as_deref(), style), (Some("Dragon"), None));
    }

    #[test]
    fn style_command_only_when_changed() {
        let c = title();
        let same = TitleStyle::default();
        assert!(style_command(&c, same).is_none());
        let new = TitleStyle {
            preset: TitlePreset::Top,
            ..same
        };
        assert!(matches!(
            style_command(&c, new),
            Some(EditCommand::EditTitle { style: Some(s), text: None, .. }) if s == new
        ));
    }
}
