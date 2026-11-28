// ------------ File Rows ------------
// A row per file: its name (full name on hover), size and version, a two-line description (all of it on hover), a
// virus-scan warning, a note about an older copy, the last install error, and the button on the right.

use peebify_ui::event::Event;
use peebify_ui::look::{Align, Content, Dim, Direction, Edges, Style};
use peebify_ui::runs::Trim;
use peebify_ui::scene::{NodeId, Scene};
use peebify_ui::Color;

use super::super::browse_mods::{line, margin_top, message, shrinking, WRAPS};
use crate::views::app::Cx;
use crate::views::components::ui::controls::{ActionButton, ButtonProps, Variant};
use crate::views::components::ui::panels::pulse;
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement, WRAPPED};
use crate::views::components::ui::{flow, label, plant_icon, plate, Icon};
use crate::views::lib::gamebanana::{GameBananaFile, GameBananaProfile};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::icons::{CHECK, DOWNLOAD, SHIELD_ALERT, X};
use crate::views::theme::{self, white, AMBER_300, RADIUS_UI, RED_300};
use super::{column, file_meta, ControlKind, EMERALD};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FilesKind {
    Waiting,
    Failed,
    Empty,
    List,
}

// Returns whether the files section shows placeholders, the failure, the empty line or the list.
pub(super) fn files_kind(profile: &GameBananaProfile, loading: bool) -> FilesKind {
    match (profile.files.is_empty(), loading, profile.files_error.is_some()) {
        (false, _, _) => FilesKind::List,
        (true, true, _) => FilesKind::Waiting,
        (true, false, true) => FilesKind::Failed,
        (true, false, false) => FilesKind::Empty,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct RowLook {
    pub(super) control: ControlKind,
    pub(super) older: bool,
    pub(super) error: Option<String>,
}

pub(super) enum Pressed {
    Retry,
    File(i64),
}

enum Control {
    Text(NodeId),
    Button(ActionButton),
}

struct FileRow {
    file_id: i64,
    name: Hint,
    about: Option<Hint>,
    notes: NodeId,
    noted: Vec<NodeId>,
    side: NodeId,
    control: Option<Control>,
    drawn: Option<RowLook>,
}

pub(super) struct Files {
    pub(super) kind: FilesKind,
    pub(super) version: u64,
    node: NodeId,
    retry: Option<ActionButton>,
    older: Option<NodeId>,
    rows: Vec<FileRow>,
}

// Adds a small wrapped note line with an optional icon.
fn note(
    scene: &mut Scene,
    parent: NodeId,
    text: &str,
    color: Color,
    icon: Option<&'static [&'static str]>,
    centered: bool,
) -> NodeId {
    let row = scene.add(parent, Content::Group);
    let align = if centered { Align::Center } else { Align::Start };
    scene.set_style(row, Style { align, gap: (6.0, 0.0), margin: margin_top(6.0), ..shrinking() });
    if let Some(shape) = icon {
        let mark = plant_icon(scene, row, Icon { shape, size: 13.0, spin: false }, color);
        let lift = margin_top(if centered { 0.0 } else { 2.0 });
        let style = Style { size: (Dim::Px(13.0), Dim::Px(13.0)), margin: lift, shrink: 0.0, ..flow() };
        scene.set_style(mark, style);
    }
    let mut look = label(text, theme::sans(12.0, 400), color);
    look.wrap = Some(WRAPS);
    let words = scene.add(row, Content::Text(look));
    scene.set_style(words, shrinking());
    row
}

// Returns the button for Install, Update or Cancel, or nothing for a plain status.
pub(super) fn button_props(kind: &ControlKind) -> Option<ButtonProps> {
    match kind {
        ControlKind::Cancel { cancelling } => Some(ButtonProps {
            label: t(if *cancelling { "common.cancelling" } else { "common.cancel" }),
            icon: Some(Icon { shape: X, size: 15.0, spin: false }),
            disabled: *cancelling,
            ..ButtonProps::default()
        }),
        ControlKind::Install { update, disabled } => Some(ButtonProps {
            label: t(if *update { "common.update" } else { "common.install" }),
            variant: Variant::Accent,
            icon: Some(Icon { shape: DOWNLOAD, size: 15.0, spin: false }),
            disabled: *disabled,
            ..ButtonProps::default()
        }),
        ControlKind::Installed | ControlKind::Installing => None,
    }
}

impl FileRow {
    // Adds a file's row with its name, meta line, description and any virus-scan warning.
    fn plant(cx: &mut Cx, list: NodeId, file: &GameBananaFile) -> Option<FileRow> {
        let scene = cx.scene()?;
        let rest = plate(white(0.04), Some((white(0.08), false)), RADIUS_UI);
        let node = scene.add(list, Content::Box(rest));
        let padding = Edges { top: 13.0, right: 17.0, bottom: 13.0, left: 17.0 };
        let style = Style { align: Align::Center, justify: Align::Between, gap: (16.0, 0.0), padding, ..flow() };
        scene.set_style(node, style);
        let left = scene.add(node, Content::Group);
        scene.set_style(left, Style { direction: Direction::Column, ..shrinking() });
        let tip = HintProps { tip: Some(file.file_name.clone()), placement: Placement::Bottom, wrap: None };
        let name = Hint::plant(cx, left, tip);
        let scene = cx.scene()?;
        scene.set_style(name.node, shrinking());
        let title = scene.add(name.node, Content::Text(line(&file.file_name, 13.5, 500, white(1.0))));
        scene.set_style(title, Style { grow: 1.0, ..shrinking() });
        let meta = file_meta(file);
        if !meta.is_empty() {
            let text = scene.add(left, Content::Text(line(&meta, 12.0, 400, white(0.45))));
            scene.set_style(text, Style { margin: margin_top(2.0), ..shrinking() });
        }
        let about = match file.description.as_deref().filter(|about| !about.is_empty()) {
            Some(about) => {
                let tip = HintProps { tip: Some(about.to_string()), placement: Placement::Bottom, wrap: Some(WRAPPED) };
                let hint = Hint::plant(cx, left, tip);
                let scene = cx.scene()?;
                scene.set_style(hint.node, Style { margin: margin_top(2.0), ..shrinking() });
                let mut look = label(about, theme::sans(12.0, 400), white(0.55));
                look.trim = Trim::Lines(2);
                let text = scene.add(hint.node, Content::Text(look));
                scene.set_style(text, Style { grow: 1.0, ..shrinking() });
                Some(hint)
            }
            None => None,
        };
        let scene = cx.scene()?;
        if !file.installable {
            let vars = [("result", Arg::Text(file.av_result.clone()))];
            let amber = Color { a: 0.9, ..AMBER_300 };
            note(scene, left, &tv("mods.browse.virusFlagged", &vars), amber, Some(SHIELD_ALERT), true);
        }
        let notes = scene.add(left, Content::Group);
        scene.set_style(notes, Style { direction: Direction::Column, ..shrinking() });
        let side = scene.add(node, Content::Group);
        scene.set_style(side, Style { align: Align::Center, shrink: 0.0, ..flow() });
        Some(FileRow { file_id: file.id, name, about, notes, noted: Vec::new(), side, control: None, drawn: None })
    }

    // Updates a row's notes and its button or status, keeping what has not changed.
    fn refresh(&mut self, cx: &mut Cx, look: RowLook) {
        let before = self.drawn.replace(look.clone());
        let noted = before.as_ref().is_some_and(|old| old.older == look.older && old.error == look.error);
        if let (false, Some(scene)) = (noted, cx.scene()) {
            for node in self.noted.drain(..) {
                scene.remove(node);
            }
            if look.older {
                self.noted.push(note(scene, self.notes, &t("mods.browse.olderVersion"), white(0.55), None, false));
            }
            if let Some(error) = &look.error {
                let red = Color { a: 0.9, ..RED_300 };
                self.noted.push(note(scene, self.notes, error, red, Some(SHIELD_ALERT), false));
            }
        }
        let props = button_props(&look.control);
        if let (Some(props), Some(Control::Button(button))) = (props.clone(), self.control.as_mut()) {
            return button.set(cx, props);
        }
        if before.as_ref().map(|old| &old.control) == Some(&look.control) && self.control.is_some() {
            return;
        }
        match self.control.take() {
            Some(Control::Button(button)) => button.remove(cx),
            Some(Control::Text(node)) => {
                if let Some(scene) = cx.scene() {
                    scene.remove(node);
                }
            }
            None => {}
        }
        let side = self.side;
        self.control = match props {
            Some(props) => Some(Control::Button(ActionButton::plant(cx, side, props))),
            None => cx.scene().map(|scene| Control::Text(status(scene, side, &look.control))),
        };
    }

    // Returns the file id when the row's button was pressed.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<i64> {
        if self.name.event(cx, event) || self.about.as_mut().is_some_and(|about| about.event(cx, event)) {
            return None;
        }
        match self.control.as_mut() {
            Some(Control::Button(button)) => button.event(cx, event).map(|_| self.file_id),
            _ => None,
        }
    }

    // Removes the row's tooltips.
    pub(super) fn remove(self, cx: &mut Cx) {
        self.name.remove(cx);
        if let Some(about) = self.about {
            about.remove(cx);
        }
    }
}

// Adds the Installed or Installing status shown in place of a button.
fn status(scene: &mut Scene, side: NodeId, kind: &ControlKind) -> NodeId {
    let row = scene.add(side, Content::Group);
    let padding = Edges { top: 0.0, right: 8.0, bottom: 0.0, left: 8.0 };
    scene.set_style(row, Style { align: Align::Center, gap: (6.0, 0.0), padding, ..flow() });
    let (text, color) = match kind {
        ControlKind::Installed => {
            plant_icon(scene, row, Icon { shape: CHECK, size: 14.0, spin: false }, EMERALD);
            (t("common.installed"), EMERALD)
        }
        _ => (t("common.installing"), white(0.55)),
    };
    let words = scene.add(row, Content::Text(label(&text, theme::sans(12.5, 400), color)));
    scene.set_style(words, flow());
    row
}

impl Files {
    // Builds the files section for its kind: placeholders, failure with Retry, empty line or rows.
    pub(super) fn plant(
        cx: &mut Cx,
        slot: NodeId,
        kind: FilesKind,
        version: u64,
        profile: &GameBananaProfile,
    ) -> Option<Files> {
        let (node, retry) = match kind {
            FilesKind::Failed => {
                let detail = profile.files_error.clone().unwrap_or_default();
                let lines = [(t("mods.browse.filesError"), 13.0, white(0.6)), (detail, 12.0, white(0.4))];
                message(cx, slot, 24.0, &lines, Some(12.0))?
            }
            FilesKind::Empty => message(cx, slot, 24.0, &[(t("mods.browse.noFiles"), 13.0, white(0.45))], None)?,
            FilesKind::Waiting | FilesKind::List => {
                let scene = cx.scene()?;
                let node = scene.add(slot, Content::Group);
                scene.set_style(node, Style { gap: (0.0, 8.0), ..column() });
                (node, None)
            }
        };
        let mut files = Files { kind, version, node, retry, older: None, rows: Vec::new() };
        match (kind, cx.scene()) {
            (FilesKind::Waiting, Some(scene)) => {
                for _ in 0..2 {
                    let bar = scene.add(node, Content::Box(plate(white(0.04), None, RADIUS_UI)));
                    scene.set_style(bar, Style { size: (Dim::Auto, Dim::Px(62.0)), ..flow() });
                    pulse(scene, bar);
                }
            }
            (FilesKind::List, _) => {
                files.rows = profile.files.iter().filter_map(|file| FileRow::plant(cx, node, file)).collect();
            }
            _ => {}
        }
        Some(files)
    }

    // Shows or hides the note about another installed file and refreshes each row.
    pub(super) fn refresh(&mut self, cx: &mut Cx, other: bool, looks: Vec<RowLook>) {
        if self.kind != FilesKind::List {
            return;
        }
        let node = self.node;
        if let Some(scene) = cx.scene() {
            match (other, self.older) {
                (true, None) => {
                    let mut look = label(&t("mods.browse.olderInstalled"), theme::sans(12.0, 400), white(0.55));
                    look.wrap = Some(WRAPS);
                    let older = scene.insert(node, 0, Content::Text(look));
                    scene.set_style(older, flow());
                    self.older = Some(older);
                }
                (false, Some(older)) => {
                    scene.remove(older);
                    self.older = None;
                }
                _ => {}
            }
        }
        for (row, look) in self.rows.iter_mut().zip(looks) {
            row.refresh(cx, look);
        }
    }

    // Reports a press on Retry or on a file's button.
    pub(super) fn event(&mut self, cx: &mut Cx, event: &Event) -> Option<Pressed> {
        if self.retry.as_mut().and_then(|retry| retry.event(cx, event)).is_some() {
            return Some(Pressed::Retry);
        }
        self.rows.iter_mut().find_map(|row| row.event(cx, event)).map(Pressed::File)
    }

    // Takes the files section, its Retry button and its rows out of the scene.
    pub(super) fn remove(self, cx: &mut Cx) {
        if let Some(retry) = self.retry {
            retry.remove(cx);
        }
        for row in self.rows {
            row.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}
