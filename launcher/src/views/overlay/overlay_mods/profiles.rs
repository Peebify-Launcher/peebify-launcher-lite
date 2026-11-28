// ------------ Overlay Mod Profiles ------------
// The profiles block of the drawer's Mods tab: its label and the loader, a chip per profile, the inline name field,
// Apply with New, Rename, Duplicate and Delete (asked about first), and the note on mods a profile lists that are gone.

use peebify_ui::event::{Access, Cursor, Event, Focus, Hit, Input, Role};
use peebify_ui::field::{self, FieldLook};
use peebify_ui::focus;
use peebify_ui::look::{Align, Content, Dim, Display, Edges, Style};
use peebify_ui::scene::{NodeId, Property, Scene};
use peebify_ui::Color;

use super::{apply, can_apply, column, compact, edit_work, gone, group, line, loader_label, missing, show, words};
use super::{OverlayMods, SELECTION};
use crate::views::app::Cx;
use crate::views::components::mods::mods_hub_row::{commit_of, Commit, EditMode};
use crate::views::components::ui::controls::{ActionButton, Variant};
use crate::views::components::ui::panels::{GroupLabel, LabelProps};
use crate::views::components::ui::tooltip::{Hint, HintProps, Placement};
use crate::views::components::ui::{activated, flow, ink_to, label, lit, pad, plain_box, plate, pressable, Ink};
use crate::views::lib::i18n::{t, tv, Arg};
use crate::views::lib::ipc_mods::ModProfile;
use crate::views::store::mods_store;
use crate::views::theme::{self, black, white, RADIUS_TILE};

const NAME_LIMIT: usize = 60;

// ------------ Profile Chips ------------
// One compact chip per profile: a dot with its tooltip on the applied one, the name and its count of installed mods.
// Picking one clears a delete question and any open row menu.

#[derive(Clone, Debug, PartialEq)]
struct ChipView {
    name: String,
    count: usize,
    selected: bool,
    applied: bool,
    disabled: bool,
    hidden: bool,
}

// Returns the name colour of a chip, full white when selected and brightening on hover otherwise.
fn chip_ink(selected: bool) -> Ink {
    if selected {
        Ink::fixed(white(1.0))
    } else {
        Ink { rest: white(0.6), hover: white(0.85) }
    }
}

pub(super) struct ProfileChip {
    key: String,
    node: NodeId,
    dot: Option<Hint>,
    name: NodeId,
    count: NodeId,
    view: Option<ChipView>,
    hovered: bool,
}

impl ProfileChip {
    // Plants a profile chip with its name and count, or nothing when the window is gone.
    fn plant(cx: &mut Cx, parent: NodeId, key: &str, view: ChipView) -> Option<ProfileChip> {
        let scene = cx.scene()?;
        let node = scene.add(parent, plain_box());
        let name = words(scene, node, label("", theme::sans(12.0, 500), white(1.0)));
        let count = words(scene, node, label("", theme::mono(10.0, 400), white(1.0)));
        let key = key.to_string();
        let mut chip = ProfileChip { key, node, dot: None, name, count, view: None, hovered: false };
        chip.set(cx, view);
        Some(chip)
    }

    // Redraws the chip for a new view, adding or dropping the applied dot, and skips an unchanged one.
    fn set(&mut self, cx: &mut Cx, view: ChipView) {
        if self.view.as_ref() == Some(&view) {
            return;
        }
        match (view.applied, self.dot.is_some()) {
            (true, false) => {
                let tip = HintProps {
                    tip: Some(t("overlay.mods.activeProfile")),
                    placement: Placement::Bottom,
                    wrap: None,
                };
                let hint = Hint::plant(cx, self.node, tip);
                if let Some(scene) = cx.scene() {
                    scene.set_style(hint.node, Style { shrink: 0.0, ..flow() });
                    let dot = scene.add(hint.node, Content::Box(plate(white(1.0), None, 3.0)));
                    scene.set_style(dot, Style { size: (Dim::Px(6.0), Dim::Px(6.0)), ..flow() });
                    scene.reorder(hint.node, 0);
                }
                self.dot = Some(hint);
            }
            (false, true) => {
                if let Some(hint) = self.dot.take() {
                    hint.remove(cx);
                }
            }
            _ => {}
        }
        if let Some(scene) = cx.scene() {
            let (fill, border) = if view.selected { (white(0.1), white(0.22)) } else { (white(0.04), white(0.1)) };
            let rest = plate(fill, Some((border, false)), RADIUS_TILE);
            let display = if view.hidden { Display::None } else { Display::Flex };
            let style = Style { display, align: Align::Center, gap: (7.0, 0.0), padding: pad(13.0, 8.0), ..flow() };
            let access = Access { checked: Some(view.selected), ..Access::new(Role::Button, &view.name) };
            scene.set_content(self.node, Content::Box(rest.clone()));
            scene.set_style(self.node, style);
            let input = pressable(Focus::Stop, view.disabled);
            scene.set_input(self.node, Input { disabled: false, inert: view.disabled, ..input });
            scene.set_states(self.node, lit(&rest, rest.clone(), None));
            scene.set_access(self.node, access);
            scene.set(self.node, Property::Opacity, if view.disabled { 0.3 } else { 1.0 });
            self.view = Some(view);
            self.shade(scene);
        }
    }

    // Colours the chip's name and count for its selection and hover.
    fn shade(&self, scene: &mut Scene) {
        let Some(view) = self.view.as_ref() else {
            return;
        };
        let ink = chip_ink(view.selected);
        let color = ink.drawn(self.hovered);
        scene.set_content(self.name, Content::Text(label(&view.name, theme::sans(12.0, 500), color)));
        let mut count = label(&view.count.to_string(), theme::mono(10.0, 400), Color { a: color.a * 0.6, ..color });
        count.tabular = true;
        scene.set_content(self.count, Content::Text(count));
        ink_to(scene, self.name, ink, self.hovered);
        ink_to(scene, self.count, ink, self.hovered);
    }

    // Tracks hover and tells whether the chip or its dot was picked while enabled.
    fn event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        if self.dot.as_mut().is_some_and(|hint| hint.event(cx, event)) {
            return false;
        }
        if let Event::Hover { node, on } = event {
            if *node == self.node {
                self.hovered = *on;
                if let Some(scene) = cx.scene() {
                    self.shade(scene);
                }
            }
            return false;
        }
        let on_dot =
            matches!(event, Event::Click { node, .. } if self.dot.as_ref().is_some_and(|dot| dot.node == *node));
        let enabled = self.view.as_ref().is_some_and(|view| !view.disabled);
        enabled && (on_dot || activated(cx, self.node, event))
    }

    // Removes the chip and its dot tooltip.
    pub(super) fn remove(self, cx: &mut Cx) {
        if let Some(hint) = self.dot {
            hint.remove(cx);
        }
        if let Some(scene) = cx.scene() {
            scene.remove(self.node);
        }
    }
}

// ------------ Name Field ------------
// The 200 px field a new or renamed profile is typed into, focused with its text selected: Enter or leaving it saves,
// Escape gives up. A new profile's field says what to type.

pub(super) struct Editor {
    pub(super) mode: EditMode,
    pub(super) frame: NodeId,
    pub(super) field: NodeId,
    focused: bool,
}

// Plants the profile name field with the draft typed in, focused and fully selected.
fn plant_editor(scene: &mut Scene, parent: NodeId, mode: EditMode, draft: &str) -> Editor {
    let frame = scene.add(parent, Content::Box(plate(black(0.3), Some((white(0.28), false)), RADIUS_TILE)));
    let size = (Dim::Px(200.0), Dim::Auto);
    scene.set_style(frame, Style { size, padding: pad(13.0, 7.0), shrink: 0.0, ..flow() });
    scene.set_input(frame, Input { hit: Hit::Box, cursor: Cursor::Text, ..Input::default() });
    let placeholder = if mode == EditMode::New { t("overlay.mods.profileName") } else { String::new() };
    let look = FieldLook {
        text: label("", theme::sans(12.0, 400), white(1.0)),
        placeholder,
        placeholder_color: white(0.3),
        caret: white(1.0),
        selection: SELECTION,
        mask: false,
        max_len: Some(NAME_LIMIT),
        digits: false,
        hidden: false,
    };
    let field = scene.add(frame, Content::Field(look));
    scene.set_input(field, field::INPUT);
    let size = (Dim::Auto, Dim::Px(18.0));
    scene.set_style(field, Style { size, grow: 1.0, min: (Dim::Px(0.0), Dim::Auto), ..flow() });
    scene.set_access(field, Access::new(Role::TextInput, &t("overlay.mods.profileName")));
    field::set_value(scene, field, draft);
    focus::focus(scene, Some(field), false);
    field::select_all(scene, field);
    Editor { mode, frame, field, focused: false }
}

// ------------ The Block ------------
// Planted once; each redraw keeps a chip per profile, puts the field after the chip it renames or after them all, then
// the line shown while loading or with no profiles, and swaps the tools for the delete question.

pub(super) struct Profiles {
    label: GroupLabel,
    dot: NodeId,
    loader: NodeId,
    chips_row: NodeId,
    pub(super) chips: Vec<ProfileChip>,
    note: NodeId,
    apply: ActionButton,
    tools: NodeId,
    new: ActionButton,
    rename: ActionButton,
    duplicate: ActionButton,
    delete: ActionButton,
    confirm: NodeId,
    ask: NodeId,
    yes: ActionButton,
    no: ActionButton,
    missing: NodeId,
    order: Vec<NodeId>,
}

// Plants the profiles block with its label, loader pill, chip row, actions and missing note.
pub(super) fn plant_profiles(cx: &mut Cx, parent: NodeId) -> Result<Profiles, String> {
    let scene = cx.scene().ok_or_else(gone)?;
    let node = group(scene, parent, column(10.0));
    let header = group(scene, node, Style { justify: Align::Between, ..line(12.0, false) });
    let label_props = LabelProps { label: t("overlay.mods.profiles"), hint: None, compact: true };
    let heading = GroupLabel::plant(cx, header, label_props);
    let scene = cx.scene().ok_or_else(gone)?;
    let pill = scene.add(header, Content::Box(plate(white(0.07), Some((white(0.15), false)), RADIUS_TILE)));
    scene.set_style(pill, Style { padding: pad(12.0, 7.0), shrink: 0.0, ..line(8.0, false) });
    let dot = scene.add(pill, plain_box());
    scene.set_style(dot, Style { size: (Dim::Px(6.0), Dim::Px(6.0)), ..flow() });
    let loader = words(scene, pill, label("", theme::sans(11.5, 500), white(1.0)));
    let chips_row = group(scene, node, line(8.0, true));
    let note = words(scene, chips_row, label("", theme::sans(12.0, 400), white(0.4)));
    let actions = group(scene, node, line(8.0, true));
    let off = |key: &str, variant| compact(t(key), variant, true);
    let apply = ActionButton::plant(cx, actions, off("overlay.mods.apply", Variant::Neutral));
    let scene = cx.scene().ok_or_else(gone)?;
    let margin = Edges { left: Dim::Auto, ..Edges::all(Dim::Px(0.0)) };
    let right = group(scene, actions, Style { margin, ..line(8.0, true) });
    let tools = group(scene, right, line(8.0, true));
    let confirm = group(scene, right, line(8.0, true));
    let ask = words(scene, confirm, label("", theme::sans(12.0, 400), white(0.7)));
    let new = ActionButton::plant(cx, tools, off("overlay.mods.newProfile", Variant::Dashed));
    let rename = ActionButton::plant(cx, tools, off("overlay.mods.rename", Variant::Neutral));
    let duplicate = ActionButton::plant(cx, tools, off("overlay.mods.duplicate", Variant::Neutral));
    let delete = ActionButton::plant(cx, tools, off("common.delete", Variant::Danger));
    let yes = ActionButton::plant(cx, confirm, off("common.yes", Variant::Danger));
    let no = ActionButton::plant(cx, confirm, off("common.no", Variant::Neutral));
    let scene = cx.scene().ok_or_else(gone)?;
    let missing = words(scene, node, label("", theme::sans(12.0, 400), white(0.45)));
    let (label, chips, order) = (heading, Vec::new(), Vec::new());
    Ok(Profiles {
        label,
        dot,
        loader,
        chips_row,
        chips,
        note,
        apply,
        tools,
        new,
        rename,
        duplicate,
        delete,
        confirm,
        ask,
        yes,
        no,
        missing,
        order,
    })
}

pub(super) struct Shown<'a> {
    pub(super) profiles: &'a [ModProfile],
    pub(super) loaded: bool,
    pub(super) active: &'a str,
    pub(super) profile: Option<&'a ModProfile>,
}

impl OverlayMods {
    // Keeps a chip per profile, sets the buttons and notes, and puts the name field in its place.
    pub(super) fn dress_profiles(&mut self, cx: &mut Cx, shown: &Shown, locked: bool, applying: bool) {
        let label_props = LabelProps { label: t("overlay.mods.profiles"), hint: None, compact: true };
        self.profiles.label.set(cx, label_props);
        let editing = self.editor.as_ref().map(|editor| editor.mode);
        let selected = shown.profile.map(|p| p.id.clone());
        let mut old = std::mem::take(&mut self.profiles.chips);
        let mut kept = Vec::with_capacity(shown.profiles.len());
        for profile in shown.profiles {
            let view = ChipView {
                name: profile.name.clone(),
                count: profile.resolved_count.max(0.0) as usize,
                selected: selected.as_deref() == Some(profile.id.as_str()),
                applied: profile.id == shown.active,
                disabled: applying,
                hidden: editing == Some(EditMode::Rename) && selected.as_deref() == Some(profile.id.as_str()),
            };
            match old.iter().position(|chip| chip.key == profile.id) {
                Some(at) => {
                    let mut chip = old.remove(at);
                    chip.set(cx, view);
                    kept.push(chip);
                }
                None => kept.extend(ProfileChip::plant(cx, self.profiles.chips_row, &profile.id, view)),
            }
        }
        for chip in old {
            chip.remove(cx);
        }
        self.profiles.chips = kept;
        let note = match (shown.loaded, shown.profiles.is_empty() && editing != Some(EditMode::New)) {
            (false, _) => Some(t("common.loading")),
            (true, true) => Some(t("overlay.mods.noProfiles")),
            (true, false) => None,
        };
        let apply_key = if applying { "overlay.mods.applying" } else { "overlay.mods.apply" };
        let p = &mut self.profiles;
        p.apply.set(cx, compact(t(apply_key), Variant::Neutral, locked || shown.profile.is_none()));
        let none = locked || shown.profile.is_none();
        p.new.set(cx, compact(t("overlay.mods.newProfile"), Variant::Dashed, locked || editing.is_some()));
        p.rename.set(cx, compact(t("overlay.mods.rename"), Variant::Neutral, none || editing.is_some()));
        p.duplicate.set(cx, compact(t("overlay.mods.duplicate"), Variant::Neutral, none));
        p.delete.set(cx, compact(t("common.delete"), Variant::Danger, none || shown.profiles.len() <= 1));
        p.yes.set(cx, compact(t("common.yes"), Variant::Danger, locked));
        p.no.set(cx, compact(t("common.no"), Variant::Neutral, false));
        let installed = self.props.mods.as_ref().is_some_and(|status| status.toolchain_installed);
        let loader = loader_label(self.props.mods.as_ref());
        let asking = shown
            .profile
            .filter(|_| self.confirm_delete)
            .map(|profile| tv("overlay.mods.deleteProfileConfirm", &[("profile", Arg::Text(profile.name.clone()))]));
        let gone_count = missing(shown.profile);
        let order: Vec<NodeId> = {
            let mut order = Vec::new();
            for chip in &self.profiles.chips {
                order.push(chip.node);
                let renamed = editing == Some(EditMode::Rename) && selected.as_deref() == Some(chip.key.as_str());
                order.extend(self.editor.as_ref().filter(|_| renamed).map(|editor| editor.frame));
            }
            order.extend(self.editor.as_ref().filter(|editor| editor.mode == EditMode::New).map(|e| e.frame));
            order.push(self.profiles.note);
            order
        };
        let Some(scene) = cx.scene() else {
            return;
        };
        let p = &mut self.profiles;
        scene.set_content(p.dot, Content::Box(plate(if installed { white(1.0) } else { white(0.35) }, None, 3.0)));
        scene.set_content(p.loader, Content::Text(label(&loader, theme::sans(11.5, 500), white(1.0))));
        scene.set_content(
            p.note,
            Content::Text(label(note.as_deref().unwrap_or(""), theme::sans(12.0, 400), white(0.4))),
        );
        show(scene, p.note, flow(), note.is_some());
        show(scene, p.tools, line(8.0, true), asking.is_none());
        show(scene, p.confirm, line(8.0, true), asking.is_some());
        scene.set_content(
            p.ask,
            Content::Text(label(asking.as_deref().unwrap_or(""), theme::sans(12.0, 400), white(0.7))),
        );
        let count = [("count", Arg::Number(gone_count as f64))];
        let mut look = label(&tv("overlay.mods.missing", &count), theme::sans(12.0, 400), white(0.45));
        look.wrap = Some(100_000.0);
        scene.set_content(p.missing, Content::Text(look));
        show(scene, p.missing, flow(), gone_count > 0);
        if order != p.order {
            for (at, node) in order.iter().enumerate() {
                scene.reorder(*node, at);
            }
            p.order = order;
        }
    }

    // Saves the name on Enter or when focus leaves the field, and focuses it when its frame is clicked.
    pub(super) fn editor_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let Some(editor) = self.editor.as_mut() else {
            return false;
        };
        let (field, frame) = (editor.field, editor.frame);
        match event {
            Event::Submit { node } if *node == field => self.commit(cx),
            Event::Focus { node, .. } if *node == Some(field) => {
                editor.focused = true;
                return false;
            }
            Event::Focus { .. } if editor.focused => self.commit(cx),
            Event::Click { node, .. } if *node == frame => {
                if let Some(scene) = cx.scene() {
                    focus::focus(scene, Some(field), false);
                }
            }
            _ => return false,
        }
        true
    }

    // Opens the name field for a new or renamed profile, closing any open one first.
    fn edit(&mut self, cx: &mut Cx, mode: EditMode, draft: &str) {
        self.close_editor(cx);
        let row = self.profiles.chips_row;
        self.editor = cx.scene().map(|scene| plant_editor(scene, row, mode, draft));
    }

    // Removes the name field if one is open.
    pub(super) fn close_editor(&mut self, cx: &mut Cx) {
        if let (Some(editor), Some(scene)) = (self.editor.take(), cx.scene()) {
            scene.remove(editor.frame);
        }
    }

    // Closes the name field and creates or renames the profile from what was typed.
    fn commit(&mut self, cx: &mut Cx) {
        let Some(editor) = self.editor.as_ref() else {
            return;
        };
        let draft = cx.scene().map(|scene| field::value(scene, editor.field)).unwrap_or_default();
        let mode = editor.mode;
        self.close_editor(cx);
        let id = self.props.game;
        match commit_of(Some(mode), &draft, self.profile(cx).as_ref()) {
            Commit::Nothing => {}
            Commit::Create(name) => mods_store::create_profile(cx, id, &name, |cx, _, created| {
                if let Some(created) = created {
                    edit_work(cx, |work| work.created = Some(created.id));
                }
            }),
            Commit::Rename { profile_id, name } => mods_store::rename_profile(cx, id, &profile_id, &name),
        }
        self.redraw(cx);
    }

    // Handles chip picks and the Apply, New, Rename, Duplicate and Delete buttons with its question.
    pub(super) fn profiles_event(&mut self, cx: &mut Cx, event: &Event) -> bool {
        let mut picked = None;
        for chip in self.profiles.chips.iter_mut() {
            if chip.event(cx, event) {
                picked = Some(chip.key.clone());
            }
        }
        if let Some(key) = picked {
            (self.selected, self.confirm_delete, self.menu) = (Some(key), false, None);
            self.redraw(cx);
            return true;
        }
        let (id, profile) = (self.props.game, self.profile(cx));
        let p = &mut self.profiles;
        if p.apply.event(cx, event).is_some() {
            if let Some(profile) = profile.as_ref() {
                apply(cx, id, profile, can_apply(&self.props));
            }
        } else if p.new.event(cx, event).is_some() {
            self.edit(cx, EditMode::New, "");
        } else if p.rename.event(cx, event).is_some() {
            if let Some(profile) = profile.as_ref() {
                self.edit(cx, EditMode::Rename, &profile.name);
            }
        } else if p.duplicate.event(cx, event).is_some() {
            if let Some(profile) = profile.as_ref() {
                mods_store::duplicate_profile(cx, id, &profile.id);
            }
        } else if p.delete.event(cx, event).is_some() {
            self.confirm_delete = true;
        } else if p.yes.event(cx, event).is_some() {
            self.confirm_delete = false;
            if let Some(profile) = profile.as_ref() {
                mods_store::remove_profile(cx, id, &profile.id);
                self.selected = None;
            }
        } else if p.no.event(cx, event).is_some() {
            self.confirm_delete = false;
        } else {
            return false;
        }
        self.redraw(cx);
        true
    }
}
